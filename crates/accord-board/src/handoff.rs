//! Versioned task inputs. The stored manifest contains references, never
//! copies of documents. Answers and other guidance stay live across retries.

use std::collections::BTreeMap;

use accord_core::record::{Escalation, QuestionState};
use accord_core::{Job, JobKind, ids};
use accord_plan::{Handoff, HandoffItem, ResolvedAgent, ResolvedPhase};
use serde_json::{Value, json};

use crate::{Board, Inputs, Task, question_answer};

/// One resolution of an implementation or review job, shared by prompts,
/// check-in and the verdict gate.
#[derive(Debug, Clone)]
pub struct TaskHandoff {
    /// Captured source references and commits.
    pub snapshot: Value,
    /// Selected, currently resolvable values.
    pub inputs: Inputs,
    /// Dependencies that no longer match the captured references.
    pub changes: Vec<String>,
    /// An older job without a manifest. Only its original task and commit
    /// are known, other sources are reconstructed at read time.
    pub legacy: bool,
    /// Current answers, tickets, rulings, guidance and source updates.
    pub live: Value,
}

fn task_role(phase: &ResolvedPhase, checker: bool) -> (Option<&ResolvedAgent>, String) {
    let agent = if checker {
        phase.check.as_ref().map(|c| &c.agent)
    } else {
        Some(&phase.author)
    };
    let role = (
        agent,
        &phase.kind,
        &phase.custom,
        phase.role_inputs(checker),
    );
    (
        agent,
        ids::sha256_hex(serde_json::to_vec(&role).expect("serializable role")),
    )
}

impl Board {
    /// Answers naming a task or its criteria, plus objective-wide decisions.
    pub fn task_answers(&self, id: &str) -> Vec<Value> {
        let task = self.task_by_id(id);
        self.questions()
            .iter()
            .filter(|q| {
                q.state == QuestionState::Answered
                    && !matches!(
                        q.data.escalation,
                        Some(Escalation::JobFailed | Escalation::NoProgress)
                    )
                    && (q.data.subject_id == id
                        || q.data
                            .blocks
                            .iter()
                            .any(|b| b == id || task.is_some_and(|t| t.data.criteria.contains(b)))
                        || (q.data.blocks.is_empty()
                            && matches!(
                                q.data.escalation,
                                None | Some(Escalation::ProductFinding)
                            )))
            })
            .filter_map(|q| {
                let answer = question_answer(q)?;
                let mut entry =
                    json!({"question_id":q.rec.id, "title":q.data.title, "answer":answer});
                if let Some(kind) = q.data.escalation {
                    entry["escalation"] = json!(kind);
                }
                Some(entry)
            })
            .collect()
    }

    fn task_guidance(&self, job: &Job, phase: &ResolvedPhase) -> Value {
        let decisions: Vec<_> = self
            .decisions()
            .iter()
            .map(|d| json!({"source": d.rec.to_ref(), "actor": d.rec.updated_by}))
            .collect();
        json!({
            "cursor":self.cursor(), "decisions":decisions,
            "answers":self.task_answers(&job.subject_id),
            "tickets":self.job_tickets(&job.id),
            "guidance":self.guidance_for(&phase.id, &job.subject_id),
            "rulings":self.rulings_for_phase(&phase.id),
        })
    }

    fn guidance_revisions(&self, live: &Value) -> BTreeMap<String, i64> {
        let mut revisions = BTreeMap::new();
        for (key, field) in [
            ("answers", "question_id"),
            ("tickets", "id"),
            ("guidance", "note"),
            ("rulings", "consultation"),
        ] {
            for item in live[key].as_array().into_iter().flatten() {
                if let Some(r) = item[field].as_str().and_then(|id| self.record(id)) {
                    revisions.insert(r.id.clone(), r.rev);
                }
            }
        }
        revisions.extend(
            self.decisions()
                .iter()
                .map(|d| (d.rec.id.clone(), d.rec.rev)),
        );
        revisions
    }

    // The published record also includes siblings. Their submissions
    // must not invalidate a review of this task's data and file list.
    fn submission(&self, phase: &ResolvedPhase, id: &str) -> Option<(accord_core::Ref, String)> {
        let p = self.published_for(&phase.id)?;
        let values = (p.data.submitted.get(id), p.data.service.get(id));
        if values == (None, None) {
            return None;
        }
        let bytes = serde_json::to_vec(&values).expect("serializable submission");
        Some((p.rec.to_ref(), ids::sha256_hex(bytes)))
    }

    fn task_manifest(&self, job: &Job, t: &Task, phase: &ResolvedPhase, inputs: &Inputs) -> Value {
        let plan = self.objective_data().plan.as_ref();
        let checker = job.kind == JobKind::Review;
        let (agent, role_hash) = task_role(phase, checker);
        let criteria: Vec<_> = t
            .data
            .criteria
            .iter()
            .filter_map(|id| self.criterion_by_id(id))
            .map(|c| c.rec.to_ref())
            .collect();
        let dependencies: Vec<_> = t
            .data
            .deps
            .iter()
            .filter_map(|id| self.task_by_id(id))
            .map(|dep| json!({"source":dep.rec.to_ref(),"head":dep.data.candidate_commit}))
            .collect();
        let mut task = json!({"source": t.rec.to_ref(), "base": t.data.base_commit, "head": t.data.candidate_commit});
        if let Some((source, hash)) = self.submission(phase, &t.rec.id) {
            task["data_source"] = json!(source);
            task["data_hash"] = json!(hash);
        }
        let includes = |item| {
            phase.role_inputs(checker).is_none_or(|list| {
                list.contains(&Handoff::Defaults) || list.contains(&Handoff::Item(item))
            })
        };
        let sections = self
            .approved_baseline()
            .filter(|_| includes(HandoffItem::Design))
            .map(|b| b.data.sections.as_slice())
            .unwrap_or_default();
        let brief = self
            .brief()
            .filter(|_| includes(HandoffItem::Brief) && self.has_current_brief())
            .map(|b| b.rec.to_ref());
        let (sources, omissions) = self.input_sources(job, phase, inputs);
        json!({
            "version":1, "phase":phase.id, "role":job.kind,
            "agent":agent.map(|a|&a.name),
            "role_hash":role_hash,
            "plan_decision":plan.map(|p|&p.decision_id),
            "skill_revision":plan.map(|p|p.skill_revision()),
            "skills":agent.map(|a|a.skills.as_slice()).unwrap_or_default(),
            "task":task, "criteria":criteria, "dependencies":dependencies,
            "brief":brief, "sections":sections,
            "inputs":sources, "omissions":omissions, "cursor":self.cursor(),
        })
    }

    /// Map exactly the paths returned by job_inputs to their record revisions.
    /// Supplied fields can live in a different record from the phase result.
    fn input_sources(
        &self,
        job: &Job,
        phase: &ResolvedPhase,
        inputs: &Inputs,
    ) -> (Vec<Value>, Vec<Value>) {
        let Some(plan) = self.plan() else {
            return (vec![], vec![]);
        };
        let checker = job.kind == JobKind::Review;
        let mut sources = BTreeMap::new();
        let mut omitted = BTreeMap::new();
        for skip in &plan.skipped {
            let path = format!("inputs.{skip}");
            omitted.insert(
                path.clone(),
                json!({"path":path,"reason":"phase skipped","required":false}),
            );
        }
        for grant in phase.typed_inputs(plan, checker) {
            let Some(source) = grant.source_phase().and_then(|id| plan.phase_by_id(id)) else {
                continue;
            };
            let id = &source.id;
            let published = self.published_for(id);
            let subject = self.accepted_subject(source).and_then(|s| self.record(&s));
            let mut fields = source.builtin_outputs().fields;
            fields.extend(source.outputs.declared.clone());
            if let Handoff::Field(_, name) = &grant {
                fields.retain(|key, _| key == name);
            }
            for (name, spec) in fields {
                let paths = inputs.field_paths(source, &name);
                if paths.is_empty() {
                    let path = format!("inputs.{id}.{name}");
                    let reason = if spec.required {
                        "required field unavailable"
                    } else {
                        "optional field omitted"
                    };
                    omitted.insert(
                        path.clone(),
                        json!({"path":path,"reason":reason,"required":spec.required}),
                    );
                    continue;
                }
                for path in paths {
                    let task = path.split('.').nth(3).and_then(|key| self.task_by_id(key));
                    let data_source = published.filter(|p| {
                        p.data.supplied.contains_key(&name)
                            || source.outputs.declared.contains_key(&name) && !source.is_document()
                            || name == "files"
                    });
                    // An explicit selection of an entire per-task field is
                    // exposed as a map, with one source per contributing task.
                    if task.is_none()
                        && data_source.is_none()
                        && subject.is_none()
                        && let Some(per_task) = inputs.value[id][&name].as_object()
                    {
                        for key in per_task.keys() {
                            if let Some(t) = self.task_by_id(key) {
                                let at = format!("{path}.{key}");
                                sources.insert(
                                    at.clone(),
                                    json!({"path":at,"field":name,"source":t.rec.to_ref()}),
                                );
                            }
                        }
                    } else if let Some(rec) = data_source
                        .map(|p| &p.rec)
                        .or_else(|| task.map(|t| &t.rec))
                        .or(subject)
                    {
                        sources.insert(
                            path.clone(),
                            json!({"path":path,"field":name,"source":rec.to_ref()}),
                        );
                    }
                }
            }
        }
        for (q, ask) in self.interface_asks() {
            let Some((id, name)) = ask.field_target() else {
                continue;
            };
            let path = format!("inputs.{id}.{name}");
            let receives_answer = ask.for_role(&phase.id, checker);
            // A late field may also be selected through another role's
            // defaults. Only the original request can hold up a result.
            if !receives_answer && !omitted.contains_key(&path) {
                continue;
            }
            if receives_answer
                && q.data
                    .answer
                    .as_ref()
                    .is_some_and(|answer| answer.option_key == crate::OPT_ANSWER)
                && inputs.value[id].get(name).is_some()
            {
                omitted.remove(&path);
                sources.insert(
                    path.clone(),
                    json!({"path":path,"field":name,"source":q.rec.to_ref()}),
                );
            } else if q.state == QuestionState::Open || ask.supply_pending(self) {
                let required = q
                    .data
                    .ticket
                    .as_ref()
                    .map_or(ask.asker_job == job.id, |ticket| {
                        ticket.job_id == job.id && ticket.blocks_result()
                    });
                let reason = if q.state == QuestionState::Open {
                    "answer pending"
                } else {
                    "supply pending"
                };
                omitted.insert(
                    path.clone(),
                    json!({"path":path,"reason":reason,"required":required}),
                );
            }
        }
        (
            sources.into_values().collect(),
            omitted.into_values().collect(),
        )
    }

    /// Pin inputs once at dispatch. Non-task jobs have their own contracts.
    pub fn capture_task_handoff(&self, job: &Job) -> Option<Value> {
        if !matches!(job.kind, JobKind::Implement | JobKind::Review) {
            return None;
        }
        let task = self.task_by_id(&job.subject_id)?;
        let phase = self.task_phase(task)?;
        let inputs = self.job_inputs(Some(phase), job.kind == JobKind::Review);
        let mut snapshot = self.task_manifest(job, task, phase, &inputs);
        snapshot["guidance_revisions"] =
            json!(self.guidance_revisions(&self.task_guidance(job, phase)));
        Some(snapshot)
    }

    /// Refresh affected work before the next attempt. Keep the original
    /// cursor for guidance-only edits. A queued job is examined every settle
    /// so check references before materializing any typed documents.
    pub fn refresh_task_handoff(&self, job: &mut Job) -> bool {
        let Some(pin) = job.input.as_ref().and_then(|i| i.get("task_handoff")) else {
            return false;
        };
        if pin["version"] != 1 {
            return false;
        }
        let changed = |source: &Value| {
            source["id"]
                .as_str()
                .is_some_and(|id| self.record(id).map(|r| r.rev) != source["rev"].as_i64())
        };
        let plan = self.objective_data().plan.as_ref();
        let Some(phase) = self
            .task_by_id(&job.subject_id)
            .and_then(|t| self.task_phase(t))
        else {
            return false;
        };
        let new_plan = pin["plan_decision"].as_str() != plan.map(|p| p.decision_id.as_str());
        let outdated = pin["phase"] != phase.id
            || (new_plan && pin["role_hash"] != task_role(phase, job.kind == JobKind::Review).1)
            || pin["skill_revision"].as_str() != plan.map(|p| p.skill_revision())
            || changed(&pin["task"]["source"])
            || (changed(&pin["task"]["data_source"])
                && self
                    .submission(phase, &job.subject_id)
                    .is_none_or(|(_, hash)| pin["task"]["data_hash"] != hash))
            || changed(&pin["brief"])
            || ["criteria", "sections", "dependencies", "inputs"]
                .iter()
                .any(|key| {
                    pin[*key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|v| changed(v.get("source").unwrap_or(v)))
                });
        if outdated
            && let Some(next) = self.capture_task_handoff(job)
            && let Some(input) = job.input.as_mut()
        {
            input["task_handoff"] = next;
            return true;
        }
        false
    }

    /// Resolve the pinned task inputs separately from current guidance.
    pub fn task_handoff(&self, job: &Job) -> Option<TaskHandoff> {
        if !matches!(job.kind, JobKind::Implement | JobKind::Review) {
            return None;
        }
        let task = self.task_by_id(&job.subject_id)?;
        let phase = self.task_phase(task)?;
        let mut inputs = self.job_inputs(Some(phase), job.kind == JobKind::Review);
        let current = self.task_manifest(job, task, phase, &inputs);
        let supplied = job.input.as_ref().and_then(|i| i.get("task_handoff"));
        let snapshot = supplied.cloned().unwrap_or_else(|| {
            let mut old = current.clone();
            old["task"]["source"] = json!({"id":job.subject_id, "rev":job.subject_rev});
            if let Some(commit) = job.input.as_ref().and_then(|i| i.get("commit")) {
                old["task"]["head"] = commit.clone();
            }
            old
        });
        let mut changes = Vec::new();
        // A plan amendment affecting another role is a live decision.
        // Compare the effective role and inputs before invalidating work.
        for key in [
            "version",
            "phase",
            "role",
            "role_hash",
            "skill_revision",
            "skills",
            "criteria",
            "dependencies",
            "brief",
            "sections",
        ] {
            if current[key] != snapshot[key] {
                changes.push(key.to_owned());
            }
        }
        for key in ["source", "head", "base", "data_hash"] {
            if current["task"][key] != snapshot["task"][key] {
                changes.push(format!("task.{key}"));
            }
        }
        if !snapshot["inputs"].is_array() {
            changes.push("inputs".to_owned());
        }
        let mut live = self.task_guidance(job, phase);
        live["omissions"] = current["omissions"].clone();
        for omission in current["omissions"].as_array().into_iter().flatten() {
            if omission["required"] == true
                && let Some(path) = omission["path"].as_str()
            {
                changes.push(path.to_owned());
            }
        }
        let mut available: BTreeMap<_, _> = current["inputs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| Some((entry["path"].as_str()?, entry)))
            .collect();
        for pin in snapshot["inputs"].as_array().into_iter().flatten() {
            let Some(path) = pin["path"].as_str() else {
                changes.push("inputs".to_owned());
                continue;
            };
            if available.remove(path) != Some(pin) {
                changes.push(path.to_owned());
                // A current body would be misleading beside an old reference.
                // The pinned revision is available through accord_record.
                let mut keys = path.strip_prefix("inputs.").unwrap_or(path).split('.');
                if let Some(name) = keys.next_back()
                    && let Some(parent) = keys.try_fold(&mut inputs.value, |v, k| v.get_mut(k))
                    && let Some(map) = parent.as_object_mut()
                {
                    map.remove(name);
                }
                inputs.notes.push(format!(
                    "{path} changed. Read the pinned revision in record history."
                ));
            }
        }
        live["additions"] = json!(available.into_values().collect::<Vec<_>>());
        let updates: Vec<_> = self
            .guidance_revisions(&live)
            .into_iter()
            .filter(|(id, rev)| {
                supplied.is_some() && snapshot["guidance_revisions"][id].as_i64() != Some(*rev)
            })
            .filter_map(|(id, _)| self.record(&id))
            .map(|r| json!({"source":r.to_ref(),"actor":r.updated_by}))
            .collect();
        live["updates"] = Value::Array(updates);
        Some(TaskHandoff {
            snapshot,
            inputs,
            changes,
            legacy: supplied.is_none(),
            live,
        })
    }
}
