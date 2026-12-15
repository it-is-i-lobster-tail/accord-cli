//! Git work cannot participate in a SQLite transaction. Run the command up
//! to the point where it needs Git, roll back the preview, journal the
//! operation, release the writer and execute it. Re-evaluate the *same*
//! command (including authentication and expected revisions) with the result.
//! Only the accepting transaction removes the journal entry.
use crate::{AttemptOutcome, Committed, Engine, Inner, SavePlan};
use accord_core::{
    Error, Identity, IntegrationOutcome, IntegrationRequest, ObservedCommit, Record, ReportRequest,
    Result, WorkspaceRef, trust::Authorization,
};
use accord_plan::{DeferredCheck, Problem};
use accord_store::WriteTx;
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex, PoisonError, Weak},
};

pub(crate) type Locks = Mutex<HashMap<String, Weak<Mutex<()>>>>;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) enum Action {
    Report(Identity, ReportRequest),
    Finish(AttemptOutcome),
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
enum Work {
    Observe(String, Option<(String, i64)>),
    Merge(IntegrationRequest, Vec<i64>),
    Save(SavePlan),
}

#[derive(Clone, Serialize, Deserialize)]
enum Output {
    Observed(Result<ObservedCommit>),
    Integrated(Result<IntegrationOutcome>),
    Saved(String),
}

impl Work {
    // Pre-audit journals cannot identify the original credential. Keep that
    // attribution unknown when revalidating a completed or pending save.
    fn preserve_legacy_attribution(&mut self, prior: &Self) {
        if let (Self::Save(new), Self::Save(old)) = (self, prior)
            && old.credential.is_none()
        {
            new.credential = None;
        }
    }

    fn execute(&self, inner: &Inner) -> Result<Output> {
        let authorized = |obj: &str| {
            inner
                .store
                .read::<_, Error, _>(|tx| inner.repository(tx, obj))
        };
        let inspector = || {
            inner
                .inspector()
                .ok_or_else(|| Error::internal("workspace inspector unavailable"))
        };
        match self {
            Self::Observe(obj, Some((task, _))) => Ok(Output::Observed(inspector()?.observe_task(
                &authorized(obj)?.root,
                obj,
                task,
            ))),
            Self::Observe(obj, None) => Ok(Output::Observed(
                inspector()?.observe_integration(&authorized(obj)?.root, obj),
            )),
            Self::Merge(req, _) => {
                let auth = authorized(&req.objective_id)?;
                if auth.root != std::path::Path::new(&req.repo_path) {
                    return Err(Error::forbidden(
                        "integration request targets a different repository",
                    ));
                }
                Ok(Output::Integrated(inspector()?.integrate(req)))
            }
            Self::Save(req) => inner.plan_source().save_plan(req).map(Output::Saved),
        }
    }
}

// Read-only inspections are cheap to repeat after a restart. Keep them out
// of the durable effect log (especially large file lists), but replay them
// in order and only against identical inputs within this command.
#[derive(PartialEq)]
enum Inspection {
    Diff {
        objective: String,
        repository: Authorization,
        task: (String, i64),
        base: String,
        head: String,
    },
    Checks {
        at: WorkspaceRef,
        repository: Authorization,
        subject_rev: Option<i64>,
        checks: Vec<DeferredCheck>,
    },
}

#[derive(Clone)]
enum Inspected {
    Files(Option<Vec<String>>),
    Problems(Vec<Problem>),
}

impl Inspection {
    fn execute(&self, inner: &Inner) -> Result<Inspected> {
        let (objective, repository) = match self {
            Self::Diff {
                objective,
                repository,
                ..
            } => (objective, repository),
            Self::Checks { at, repository, .. } => (&at.objective_id, repository),
        };
        let auth = inner
            .store
            .read::<_, Error, _>(|tx| inner.repository(tx, objective))?;
        if &auth != repository {
            return Err(changed());
        }
        let inspector = inner
            .inspector()
            .ok_or_else(|| Error::internal("workspace inspector unavailable"))?;
        match self {
            Self::Diff { base, head, .. } => inspector
                .changed_files(&auth.root.to_string_lossy(), base, head)
                .map(Inspected::Files),
            Self::Checks { at, checks, .. } => {
                crate::typed::inspect_checks(inspector.as_ref(), at, checks)
                    .map(Inspected::Problems)
            }
        }
    }
}

#[derive(Default)]
struct Inspections {
    done: Vec<(Inspection, Result<Inspected>)>,
    pending: Option<Inspection>,
    cursor: usize,
}

#[derive(Default, Serialize, Deserialize)]
struct Journal {
    done: Vec<(Work, Output)>,
    pending: Option<Work>,
    #[serde(skip)]
    cursor: usize,
    #[serde(skip)]
    inspections: Inspections,
}

#[derive(Clone, Default)]
pub(crate) struct Git(Rc<RefCell<Journal>>);

fn changed() -> Error {
    Error::conflict("Git operation inputs changed; review current state before retrying")
}

const PENDING_SAVE: &str = "pending";

impl Git {
    fn inspect(&self, request: Inspection) -> Result<Inspected> {
        let mut journal = self.0.borrow_mut();
        let reads = &mut journal.inspections;
        if let Some((prior, result)) = reads.done.get(reads.cursor) {
            if prior != &request {
                return Err(changed());
            }
            reads.cursor += 1;
            return result.clone();
        }
        reads.pending = Some(request);
        Err(changed())
    }

    pub fn changed_files(
        &self,
        repository: Authorization,
        task: &Record,
        base: &str,
        head: &str,
    ) -> Result<Option<Vec<String>>> {
        match self.inspect(Inspection::Diff {
            objective: task.objective_id.clone(),
            repository,
            task: (task.id.clone(), task.rev),
            base: base.into(),
            head: head.into(),
        })? {
            Inspected::Files(files) => Ok(files),
            _ => Err(changed()),
        }
    }

    pub fn check_references(
        &self,
        repository: Authorization,
        at: WorkspaceRef,
        subject_rev: Option<i64>,
        checks: Vec<DeferredCheck>,
    ) -> Result<Vec<Problem>> {
        match self.inspect(Inspection::Checks {
            at,
            repository,
            subject_rev,
            checks,
        })? {
            Inspected::Problems(problems) => Ok(problems),
            _ => Err(changed()),
        }
    }

    /// Read the plan file as it will exist after this report's staged save.
    pub fn plan_text(
        &self,
        src: &dyn crate::PlanSource,
        name: &str,
        rev: &str,
    ) -> Result<Option<String>> {
        if let Some(Work::Save(save)) = &self.0.borrow().pending
            && (rev.is_empty() || rev == PENDING_SAVE)
        {
            if name == save.name {
                return Ok(Some(save.yaml.clone()));
            }
            return src.plan_text(name, "");
        }
        src.plan_text(name, rev)
    }

    fn lookup(&self, mut work: Work) -> Result<Option<Output>> {
        let mut journal = self.0.borrow_mut();
        let n = journal.cursor;
        if let Some((prior, result)) = journal.done.get(n) {
            work.preserve_legacy_attribution(prior);
            if *prior != work {
                return Err(changed());
            }
            let value = result.clone();
            journal.cursor += 1;
            return Ok(Some(value));
        }
        if journal.pending.is_some() {
            return Err(Error::invalid("submit each plan file change separately"));
        }
        journal.pending = Some(work);
        Ok(None)
    }
    pub fn observe(&self, obj: &str, task: Option<(&str, i64)>) -> Result<Result<ObservedCommit>> {
        match self.lookup(Work::Observe(
            obj.into(),
            task.map(|(id, rev)| (id.into(), rev)),
        ))? {
            Some(Output::Observed(r)) => Ok(r),
            _ => Err(changed()),
        }
    }
    pub fn integrate(
        &self,
        req: IntegrationRequest,
        revs: Vec<i64>,
    ) -> Result<Result<IntegrationOutcome>> {
        match self.lookup(Work::Merge(req, revs))? {
            Some(Output::Integrated(r)) => Ok(r),
            _ => Err(changed()),
        }
    }
    pub fn save(&self, req: SavePlan) -> Result<String> {
        match self.lookup(Work::Save(req))? {
            Some(Output::Saved(commit)) => Ok(commit),
            // Preflight the entire report before changing a tracked plan.
            None => Ok(PENDING_SAVE.into()),
            _ => Err(changed()),
        }
    }
}

fn key(obj: &str) -> String {
    format!("engine.git.{obj}")
}
fn encode(action: &Action, git: &Git) -> Result<String> {
    serde_json::to_string(&(action, &*git.0.borrow()))
        .map_err(|e| Error::internal(format!("encode Git journal: {e}")))
}
fn decode(s: &str) -> Result<(Action, Journal)> {
    serde_json::from_str(s).map_err(|e| Error::internal(format!("decode Git journal: {e}")))
}

impl Inner {
    pub(crate) fn write_with_git<T>(
        &self,
        obj: &str,
        action: &Action,
        mut f: impl FnMut(&mut WriteTx<'_>, Git) -> Result<(T, Option<Committed>)>,
    ) -> Result<T> {
        // Serialize only this objective. Heartbeats and other objectives can
        // continue to use the single writer while the checkout is busy.
        let lock = {
            let mut locks = self.effects.lock().unwrap_or_else(PoisonError::into_inner);
            locks.retain(|_, v| v.strong_count() > 0);
            let weak = locks.entry(obj.to_owned()).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                *weak = Arc::downgrade(&lock);
                lock
            })
        };
        let _hold = lock.lock().unwrap_or_else(PoisonError::into_inner);
        let key = key(obj);
        let prior = self
            .store
            .read::<_, Error, _>(|tx| Ok(tx.get_meta(&key)?))?;
        let git = Git::default();
        let mut recorded = prior.is_some();
        let mut resume = None;
        if let Some(text) = prior {
            let (original, mut journal) = decode(&text)?;
            if &original != action {
                return Err(Error::conflict(
                    "an interrupted Git operation needs reconciliation",
                ));
            }
            resume = journal.pending.take();
            *git.0.borrow_mut() = journal;
        }
        loop {
            git.0.borrow_mut().cursor = 0;
            git.0.borrow_mut().inspections.cursor = 0;
            let mut preview_ok = false;
            let result = self.write(|tx| {
                let pair = f(tx, git.clone())?;
                let journal = git.0.borrow();
                if journal.pending.is_some() {
                    preview_ok = true;
                    return Err(Error::internal("preview only"));
                }
                if journal.cursor != journal.done.len()
                    || journal.inspections.cursor != journal.inspections.done.len()
                    || resume.is_some()
                {
                    return Err(changed());
                }
                if recorded {
                    tx.remove_meta(&key)?;
                }
                Ok(pair)
            });
            let inspection = git.0.borrow_mut().inspections.pending.take();
            if let Some(request) = inspection {
                // Discard any uncommitted plan preview. The full command will
                // stage it again after we have checked these references.
                git.0.borrow_mut().pending = None;
                let output = request.execute(self);
                git.0.borrow_mut().inspections.done.push((request, output));
                continue;
            }
            let Some(mut work) = git.0.borrow().pending.clone() else {
                if recorded
                    && result.is_err()
                    && !git
                        .0
                        .borrow()
                        .done
                        .iter()
                        .any(|(_, o)| matches!(o, Output::Saved(_)))
                {
                    self.store
                        .write::<_, Error, _>(|tx| Ok(tx.remove_meta(&key)?))?;
                }
                return result;
            };
            if let Some(old) = resume.take() {
                work.preserve_legacy_attribution(&old);
                if old != work {
                    return Err(changed());
                }
                git.0.borrow_mut().pending = Some(work.clone());
            }
            // Plan writes require a successful dry run, including settlement.
            if matches!(work, Work::Save(_)) && !preview_ok {
                if recorded {
                    self.store
                        .write::<_, Error, _>(|tx| Ok(tx.remove_meta(&key)?))?;
                }
                return result;
            }
            self.store
                .write::<_, Error, _>(|tx| Ok(tx.set_meta(&key, &encode(action, &git)?)?))?;
            recorded = true;
            let output = match work.execute(self) {
                Ok(o) => o,
                Err(e) => {
                    self.store
                        .write::<_, Error, _>(|tx| Ok(tx.remove_meta(&key)?))?;
                    return Err(e);
                }
            };
            {
                let mut journal = git.0.borrow_mut();
                journal.pending = None;
                journal.done.push((work, output));
            }
            self.store
                .write::<_, Error, _>(|tx| Ok(tx.set_meta(&key, &encode(action, &git)?)?))?;
        }
    }
}

impl Engine {
    /// Reconcile interrupted operations after attaching the inspector, before
    /// revoking old attempts or claiming any new work.
    pub fn recover_git(&self) -> Result<()> {
        for obj in self.list_objectives(&Identity::User)? {
            if let Some(text) = self.query(|tx| Ok(tx.get_meta(&key(&obj.id))?))? {
                let (action, journal) = decode(&text)?;
                if matches!(journal.pending, Some(Work::Observe(..))) {
                    // No observed commit was durably recorded. The former
                    // worker may still be writing. Leave its unaccepted report
                    // to normal attempt recovery, which checks group ownership.
                    self.exec(|tx| Ok(tx.remove_meta(&key(&obj.id))?))?;
                    continue;
                }
                let result = match action {
                    // Only the journal can replay the old owner's exact request.
                    // Keep the original attempt and token invalid for live callers.
                    Action::Report(who, req) => match who.attempt_id() {
                        Some(id) => {
                            self.query(|tx| Ok(tx.get_attempt(id)?.owner))
                                .and_then(|owner| {
                                    crate::report::report(&self.inner, &who, req, &owner)
                                })
                        }
                        None => self.report(&who, req),
                    }
                    .map(|_| ()),
                    Action::Finish(out) => self.finish_attempt(out),
                };
                if let Err(e) = result {
                    tracing::error!(objective=%obj.id,error=%e,"interrupted Git operation was not accepted");
                }
            }
        }
        Ok(())
    }
}
