//! Communication judgments: agents' tickets (questions, interface requests
//! and consultations an agent made, with what each blocks), consultations
//! and rulings, manager guidance and notes, and the manager's inbox.
//!
//! A ticket is the record of a request an agent made — its ID is the
//! request's record ID. Only a ticket that blocks `result` holds its job
//! back (the agent may not submit and parks); `nothing` and `part` tickets
//! block no scheduling at all.

use std::collections::HashMap;

use accord_core::record::{ConsultationState, Escalation, QuestionState, Ticket, TicketBlocks};
use accord_core::{Job, JobState};
use accord_plan::ResolvedPhase;
use serde::Serialize;
use serde_json::{Value, json};

use crate::board::{Board, Consultation, Question};
use crate::interface::InterfaceAsk;

/// The answer a ticket received, as delivered to the asking agent.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TicketView {
    /// The ticket (the request's record ID).
    pub id: String,
    /// `question`, `interface` or `consultation`.
    pub kind: &'static str,
    /// `open`, `answered`, `withdrawn`, `redirected` (a consultation the
    /// user answers instead) or `supplying` (an agreed interface request
    /// whose field is not supplied yet).
    pub status: &'static str,
    /// What the answer blocks.
    pub blocks: TicketBlocks,
    /// The part it blocks.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub part: String,
    /// The asking job.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job_id: String,
    /// What was asked (title or question).
    pub asked: String,
    /// The answer as typed data, once there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
}

impl TicketView {
    /// Whether the ticket still waits for its answer.
    pub fn is_open(&self) -> bool {
        matches!(self.status, "open" | "redirected" | "supplying")
    }

    /// Whether it is open and blocks the asking job's result.
    pub fn blocks_result_open(&self) -> bool {
        self.is_open() && self.blocks == TicketBlocks::Result
    }
}

/// One open request that shares an answer with the other requests in an inbox item.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxBlock {
    /// The request's record ID.
    pub question_id: String,
    /// What this request blocks.
    pub what: String,
    /// The asking job, when a worker asked.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub job: String,
    /// The affected part of that job, for a partial blocker.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub part: String,
}

/// One item of the manager's inbox (what `accord_questions` returns).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxItem {
    /// The question.
    pub question_id: String,
    /// What it blocks: `result` (an agent waits for it), `part`,
    /// `nothing`, `phase` (an approval or a dispute holds a phase), or
    /// `objective` (the objective waits for it).
    pub blocks: String,
    /// The manager's rewrite for the user (`add_context`), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manager_summary: Option<String>,
    /// Questions merged into this one (answering it answers them).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub merged: Vec<String>,
    /// The original question and its open descendants, most urgent first.
    pub affected: Vec<InboxBlock>,
    /// The manager's order (0: none).
    #[serde(skip_serializing_if = "is_zero")]
    pub order: i64,
}

/// The place of an inbox item by what it blocks: `result` first, then
/// `objective`, `phase`, `part` and `nothing`.
pub fn inbox_rank(blocks: &str) -> usize {
    match blocks {
        "result" => 0,
        "objective" => 1,
        "phase" => 2,
        "part" => 3,
        _ => 4,
    }
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Default)]
struct MergeParents<'a>(HashMap<&'a str, &'a str>);

impl MergeParents<'_> {
    fn descends_from<'a>(&'a self, mut id: &'a str, ancestor: &str) -> bool {
        loop {
            if id == ancestor {
                return true;
            }
            let Some(parent) = self.0.get(id) else {
                return false;
            };
            id = parent;
        }
    }

    fn root<'a>(&'a self, mut id: &'a str) -> &'a str {
        while let Some(parent) = self.0.get(id) {
            id = parent;
        }
        id
    }
}

/// The current answer shared by job inputs, check-in tickets and prompts.
pub fn question_answer(q: &Question) -> Option<Value> {
    if q.state != QuestionState::Answered {
        return None;
    }
    let a = q.data.answer.as_ref()?;
    let mut v = json!({
        "question_id": q.rec.id, "question_rev": q.rec.rev,
        "answered_by": "user", "overrode_manager": q.data.overridden_manager.is_some()
    });
    if !a.option_key.is_empty() {
        v["option_key"] = json!(a.option_key);
        if let Some(option) = q.data.options.iter().find(|o| o.key == a.option_key) {
            v["option_label"] = json!(option.label);
            v["consequences"] = json!(option.consequences);
        }
    }
    if !a.text.is_empty() {
        v["text"] = json!(a.text);
    }
    if let Some(x) = &a.value {
        v["value"] = x.clone();
    }
    if let Some(m) = &q.data.manager {
        v["answered_by"] = json!("manager");
        v["based_on"] = json!(m.based_on);
        v["ability"] = json!(m.ability);
    }
    Some(v)
}

impl Board {
    /// The open questions that are agent requests (with a ticket).
    fn is_ticket_question(q: &Question) -> bool {
        q.data.ticket.is_some()
    }

    /// Whether `q` is an agent request whose ticket blocks no scheduling
    /// (every agent request: tickets hold back only their own job's
    /// result).
    pub fn question_is_ticket(&self, q: &Question) -> bool {
        Self::is_ticket_question(q)
    }

    /// Every ticket of the objective, oldest first.
    pub fn tickets(&self) -> Vec<TicketView> {
        let mut out = Vec::new();
        for q in self.questions() {
            let Some(t) = &q.data.ticket else {
                continue;
            };
            out.push(self.question_ticket(q, t));
        }
        for c in self.consultations() {
            let Some(t) = &c.data.ticket else {
                continue;
            };
            out.push(self.consultation_ticket(c, t));
        }
        out
    }

    fn question_ticket(&self, q: &Question, t: &Ticket) -> TicketView {
        let interface = q.data.escalation == Some(Escalation::InterfaceRequest);
        let ask: Option<InterfaceAsk> = if interface {
            q.data
                .interface
                .clone()
                .and_then(|v| serde_json::from_value(v).ok())
        } else {
            None
        };
        let status = match q.state {
            QuestionState::Open => "open",
            QuestionState::Withdrawn => "withdrawn",
            QuestionState::Answered if ask.as_ref().is_some_and(|a| a.supply_pending(self)) => {
                "supplying"
            }
            QuestionState::Answered => "answered",
        };
        let mut answer = question_answer(q);
        if let (Some(a), Some(v)) = (&ask, answer.as_mut())
            && !a.outcome.is_empty()
        {
            v["outcome"] = json!(a.outcome);
            if let Some((from, name)) = a.field_target() {
                v["path"] = json!(format!("{from}.{name}"));
            }
        }
        TicketView {
            id: q.rec.id.clone(),
            kind: if interface { "interface" } else { "question" },
            status,
            blocks: t.blocks,
            part: t.part.clone(),
            job_id: t.job_id.clone(),
            asked: q.data.title.clone(),
            answer,
        }
    }

    fn consultation_ticket(&self, c: &Consultation, t: &Ticket) -> TicketView {
        let (status, answer) = match c.state {
            ConsultationState::Open => ("open", None),
            ConsultationState::Withdrawn => ("withdrawn", None),
            ConsultationState::Answered => ("answered", Some(consultation_answer(c))),
            ConsultationState::Redirected => {
                match self
                    .question_by_id(&c.data.redirected_to)
                    .filter(|q| q.state == QuestionState::Answered)
                {
                    Some(q) => ("answered", question_answer(q)),
                    None => ("redirected", None),
                }
            }
        };
        TicketView {
            id: c.rec.id.clone(),
            kind: "consultation",
            status,
            blocks: t.blocks,
            part: t.part.clone(),
            job_id: t.job_id.clone(),
            asked: c.data.question.clone(),
            answer,
        }
    }

    /// The tickets of one job.
    pub fn job_tickets(&self, job_id: &str) -> Vec<TicketView> {
        self.tickets()
            .into_iter()
            .filter(|t| t.job_id == job_id)
            .collect()
    }

    /// The open tickets of `job_id` that block its result.
    pub fn open_result_tickets(&self, job_id: &str) -> Vec<String> {
        self.job_tickets(job_id)
            .into_iter()
            .filter(TicketView::blocks_result_open)
            .map(|t| t.id)
            .collect()
    }

    /// The parked jobs (state waiting).
    pub fn waiting_jobs(&self) -> Vec<&Job> {
        self.jobs()
            .iter()
            .filter(|j| j.state == JobState::Waiting)
            .collect()
    }

    // ------------------------------------------------------------ consultations

    /// Consultations asked by agents of `phase_id` (as asker) that count
    /// against its `talk_to` bound for `target` (redirected ones count;
    /// disputes do not).
    pub fn consultations_of(&self, asker_phase: &str, target: &str) -> usize {
        self.consultations()
            .iter()
            .filter(|c| {
                c.data.dispute.is_none()
                    && c.data.asker_phase == asker_phase
                    && c.data.target == target
                    && c.state != ConsultationState::Withdrawn
            })
            .count()
    }

    /// The open dispute consultation for a no-accord subject, if any.
    pub fn open_dispute(&self, what: &str, subject: &str) -> Option<&Consultation> {
        self.disputes(what, subject)
            .into_iter()
            .find(|c| c.state == ConsultationState::Open)
    }

    /// The dispute consultations of a no-accord subject (`what` as in
    /// [`accord_core::record::Dispute::what`]), oldest first.
    pub fn disputes(&self, what: &str, subject: &str) -> Vec<&Consultation> {
        self.consultations()
            .iter()
            .filter(|c| {
                c.data
                    .dispute
                    .as_ref()
                    .is_some_and(|d| d.what == what && d.subject == subject)
            })
            .collect()
    }

    /// The rulings given on disputes in phase `phase_id`, oldest first:
    /// `{consultation, ruling, answer, by, decision}`.
    pub fn rulings_for_phase(&self, phase_id: &str) -> Vec<Value> {
        self.consultations()
            .iter()
            .filter(|c| c.state == ConsultationState::Answered)
            .filter(|c| c.data.dispute.as_ref().is_some_and(|d| d.phase == phase_id))
            .map(|c| {
                json!({
                    "consultation": c.rec.id,
                    "consulted": c.data.target,
                    "ruling": c.data.ruling,
                    "answer": c.data.answer,
                    "by": c.data.answered_by,
                    "decision": c.data.decision,
                    "subject": c.data.dispute.as_ref().map(|d| d.subject.clone()),
                })
            })
            .collect()
    }

    /// Whether `phase` needed a consultation or a ruling (`human.when:
    /// consulted`): one of its agents consulted another phase, or a
    /// dispute in it was put to a consulted agent.
    pub fn phase_consulted(&self, phase: &ResolvedPhase) -> bool {
        self.consultations().iter().any(|c| {
            c.state != ConsultationState::Withdrawn
                && (c.data.asker_phase == phase.id
                    || c.data.dispute.as_ref().is_some_and(|d| d.phase == phase.id))
        })
    }

    // ------------------------------------------------------------ manager

    /// The manager's guidance for the agents of `phase_id` or of task
    /// `task_id` (`{note, text, at}`), oldest first.
    pub fn guidance_for(&self, phase_id: &str, task_id: &str) -> Vec<Value> {
        self.manager_notes()
            .iter()
            .filter(|n| n.data.kind == "guidance")
            .filter(|n| {
                (!phase_id.is_empty() && n.data.target == phase_id)
                    || (!task_id.is_empty() && n.data.target == task_id)
            })
            .map(|n| json!({"note": n.rec.id, "text": n.data.text, "ability": n.data.ability}))
            .collect()
    }

    /// The manager's context note on inbox item `qid` (the latest).
    fn context_for(&self, qid: &str) -> Option<&crate::board::ManagerNote> {
        self.manager_notes()
            .iter()
            .filter(|n| n.data.kind == "context" && n.data.target == qid)
            .max_by_key(|n| n.data.context_sequence)
    }

    /// Manager-identified duplicates can share an answer only when both are
    /// ordinary questions and their choices have the same meaning.
    pub fn can_merge_questions(&self, target: &str, duplicate: &str) -> bool {
        let Some((a, b)) = self
            .question_by_id(target)
            .zip(self.question_by_id(duplicate))
        else {
            return false;
        };
        target != duplicate
            && a.data.escalation.is_none()
            && b.data.escalation.is_none()
            && a.data.title == b.data.title
            && a.data.context == b.data.context
            && a.data.options == b.data.options
    }

    /// Replay context replacements in creation order. Reassignment transfers
    /// ownership permanently, even if the new parent later drops the child.
    fn recorded_merge_parents(&self) -> MergeParents<'_> {
        let mut parents = MergeParents::default();
        let mut notes: Vec<_> = self
            .manager_notes()
            .iter()
            .filter(|n| n.data.kind == "context")
            .collect();
        // Stable sorting keeps the board's record order among legacy notes.
        notes.sort_by_key(|n| n.data.context_sequence);
        for note in notes {
            let target = note.data.target.as_str();
            parents.0.retain(|_, parent| *parent != target);
            for child in &note.data.merges {
                if self.can_merge_questions(target, child) && !parents.descends_from(target, child)
                {
                    parents.0.insert(child, target);
                }
            }
        }
        parents
    }

    fn merge_parents(&self) -> MergeParents<'_> {
        let mut parents = self.recorded_merge_parents();
        parents.0.retain(|child, parent| {
            [child, parent].iter().all(|id| {
                self.question_by_id(id)
                    .is_some_and(|q| q.state == QuestionState::Open)
            })
        });
        parents
    }

    /// Would attaching any of these children make the target its own ancestor?
    pub fn merge_would_cycle(&self, target: &str, children: &[String]) -> bool {
        let parents = self.recorded_merge_parents();
        children
            .iter()
            .any(|child| parents.descends_from(target, child))
    }

    /// The current open parent of a merged question.
    pub fn merged_into(&self, qid: &str) -> Option<String> {
        self.merge_parents().0.get(qid).map(|id| (*id).to_owned())
    }

    /// Whether this question is displayed under an open ancestor in the inbox.
    pub fn merged_away(&self, q: &Question) -> bool {
        self.merged_into(&q.rec.id).is_some()
    }

    /// All open descendants share an answer, including nested duplicates.
    pub fn merged_open(&self, qid: &str) -> Vec<&Question> {
        let parents = self.merge_parents();
        self.open_questions()
            .into_iter()
            .filter(|q| q.rec.id != qid && parents.descends_from(&q.rec.id, qid))
            .collect()
    }

    /// What an open question blocks, for the inbox.
    pub fn question_blocks(&self, q: &Question) -> String {
        if let Some(t) = &q.data.ticket {
            return t.blocks.as_str().to_owned();
        }
        match q.data.escalation {
            Some(
                Escalation::DesignRounds
                | Escalation::PlanRounds
                | Escalation::ReviewCycles
                | Escalation::OutputRounds
                | Escalation::CorrectionRounds
                | Escalation::PhaseApproval
                | Escalation::TaskBlocked,
            ) => "phase".into(),
            _ if q.data.blocks.is_empty() => "objective".into(),
            _ => "phase".into(),
        }
    }

    /// The manager's inbox: every open question of the objective (agent
    /// questions, `ask_human` steps, phase approvals, acceptance,
    /// interface requests and the service's other questions), ordered by
    /// what each blocks — result-blocking first, then objective, phase,
    /// part, nothing — and then by the manager's order and age. Each item
    /// keeps its question (the original request); with `add_context` the
    /// manager's rewrite is attached.
    pub fn inbox(&self) -> Vec<(&Question, InboxItem)> {
        let rank = inbox_rank;
        let parents = self.merge_parents();
        let mut descendants: HashMap<&str, Vec<&Question>> = HashMap::new();
        for question in self.open_questions() {
            let id = question.rec.id.as_str();
            let root = parents.root(id);
            if root != id {
                descendants.entry(root).or_default().push(question);
            }
        }
        let mut items: Vec<(&Question, InboxItem)> = self
            .open_questions()
            .into_iter()
            .filter(|q| !parents.0.contains_key(q.rec.id.as_str()))
            .map(|q| {
                let note = self.context_for(&q.rec.id);
                let children = descendants.remove(q.rec.id.as_str()).unwrap_or_default();
                let mut affected: Vec<_> = std::iter::once(q)
                    .chain(children.iter().copied())
                    .map(|request| {
                        let ticket = request.data.ticket.as_ref();
                        InboxBlock {
                            question_id: request.rec.id.clone(),
                            what: self.question_blocks(request),
                            job: ticket.map(|t| t.job_id.clone()).unwrap_or_default(),
                            part: ticket.map(|t| t.part.clone()).unwrap_or_default(),
                        }
                    })
                    .collect();
                affected.sort_by_key(|request| rank(&request.what));
                let item = InboxItem {
                    question_id: q.rec.id.clone(),
                    blocks: affected[0].what.clone(),
                    manager_summary: note.map(|n| n.data.text.clone()),
                    merged: children.iter().map(|child| child.rec.id.clone()).collect(),
                    affected,
                    order: note.map_or(0, |n| n.data.order),
                };
                (q, item)
            })
            .collect();
        items.sort_by(|(qa, a), (qb, b)| {
            let oa = if a.order == 0 { i64::MAX } else { a.order };
            let ob = if b.order == 0 { i64::MAX } else { b.order };
            rank(&a.blocks)
                .cmp(&rank(&b.blocks))
                .then(oa.cmp(&ob))
                .then(crate::board::record_order(&qa.rec, &qb.rec))
        });
        items
    }
}

/// The typed answer of an answered consultation.
pub fn consultation_answer(c: &Consultation) -> Value {
    let mut v = json!({
        "consultation": c.rec.id,
        "answer": c.data.answer,
        "answered_by": c.data.answered_by,
        "consulted": c.data.target,
    });
    if let Some(r) = c.data.ruling {
        v["ruling"] = json!(r);
    }
    if let Some(d) = &c.data.data {
        v["data"] = d.clone();
    }
    v
}

impl Board {
    /// Consultations for the decisions view, oldest first.
    pub fn consultation_items(&self) -> Vec<Value> {
        self.consultations()
            .iter()
            .map(|c| {
                json!({
                    "id": c.rec.id,
                    "state": c.state,
                    "asker": c.data.asker,
                    "asker_phase": c.data.asker_phase,
                    "consulted": c.data.target,
                    "question": c.data.question,
                    "chain": c.data.chain,
                    "dispute": c.data.dispute.as_ref().map(|d| json!({
                        "phase": d.phase, "what": d.what, "subject": d.subject, "step": d.step,
                    })),
                    "answer": c.data.answer,
                    "ruling": c.data.ruling,
                    "answered_by": c.data.answered_by,
                    "redirected_to": c.data.redirected_to,
                    "decision": c.data.decision,
                })
            })
            .collect()
    }

    /// The manager's requests and notes, oldest first.
    pub fn manager_activity(&self) -> Vec<Value> {
        let mut out: Vec<(OffsetDateTimeKey, Value)> = Vec::new();
        for r in self.manager_requests() {
            out.push((
                key_of(&r.rec),
                json!({
                    "request": r.rec.id,
                    "trigger": r.data.trigger,
                    "state": r.state,
                    "question": r.data.question,
                    "refs": r.data.refs,
                    "answer": r.data.answer,
                    "based_on": r.data.based_on,
                    "failure": r.data.failure,
                }),
            ));
        }
        for n in self.manager_notes() {
            out.push((
                key_of(&n.rec),
                json!({
                    "note": n.rec.id,
                    "kind": n.data.kind,
                    "ability": n.data.ability,
                    "target": n.data.target,
                    "text": n.data.text,
                    "based_on": n.data.based_on,
                }),
            ));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out.into_iter().map(|(_, v)| v).collect()
    }
}

type OffsetDateTimeKey = (i128, String);

fn key_of(r: &accord_core::Record) -> OffsetDateTimeKey {
    (r.created_at.unix_timestamp_nanos(), r.id.clone())
}
