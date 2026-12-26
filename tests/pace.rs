//! Overlap the independent steps of one card and hold it to what the same steps give in turn.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use kamishibai::application::{
    CardProduction, GenerationControl, GenerationCostLedger, GenerationRun, GenerationScope,
};
use kamishibai::gemini::EmbeddedPrompts;
use kamishibai::generation::{VisualFailure, VisualResult};
use kamishibai::models::{
    GenerationStage, ModelOutput, ModelProvider, ModelReply, ModelRequest, Pace, Parts,
};
use kamishibai::session::{
    Artifact, ArtifactSlot, CardDraft, CostRecord, EngineEvent, GenerationCost, LanguagePair,
    SentenceAxis, SentenceLabelSelection,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

/// What to do with a request, by its stage and by how many of that stage came before it.
type Plan = fn(GenerationStage, usize) -> Turn;

/// One reported step: its card, its artifact, what became of it, and why it failed.
type Step = (usize, Artifact, EngineEvent, Option<String>);

/// What the studio does with one request.
enum Turn {
    /// Give the ready answer.
    Answer,
    /// Give the ready answer once all of these have been asked for.
    After(&'static [GenerationStage]),
    /// Give this text instead of the ready answer.
    Say(Value),
    /// Charge for the request and give back an empty answer.
    Silence,
    /// Charge for the request and refuse it.
    Refuse,
    /// Lose the line before any answer.
    Fail,
    /// Once all of these have been asked for, stop the whole job and leave the request unsent.
    Stop(&'static [GenerationStage]),
}

/// One request the studio let in.
struct Asked {
    stage: GenerationStage,
    text: String,
    thread: ThreadId,
}

/// Every request in the order it came, and whether the job is stopped.
#[derive(Default)]
struct Log {
    stopped: bool,
    requests: Vec<Asked>,
}

/// Plays every model of a job by one plan and carries its stop button.
struct Studio {
    plan: Plan,
    log: Mutex<Log>,
    arrived: Condvar,
}

impl Studio {
    fn playing(plan: Plan) -> Self {
        Self {
            plan,
            log: Mutex::default(),
            arrived: Condvar::new(),
        }
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log
            .lock()
            .expect("the request log must stay available")
    }

    /// List the complete requests of one stage, first to last.
    fn asked(&self, stage: GenerationStage) -> Vec<String> {
        self.log()
            .requests
            .iter()
            .filter(|asked| asked.stage == stage)
            .map(|asked| asked.text.clone())
            .collect()
    }

    /// List the stages that were asked for from any thread but this one.
    fn strayed(&self) -> BTreeSet<GenerationStage> {
        let caller = thread::current().id();
        self.log()
            .requests
            .iter()
            .filter(|asked| asked.thread != caller)
            .map(|asked| asked.stage)
            .collect()
    }

    /// Let the job go on after a stop.
    fn resume(&self) {
        self.log().stopped = false;
    }

    /// Let one request in and count those of its stage before it, unless the job is stopped.
    fn admit(&self, stage: GenerationStage, request: &ModelRequest) -> Option<usize> {
        let mut log = self.log();
        if log.stopped {
            return None;
        }
        let before = log
            .requests
            .iter()
            .filter(|asked| asked.stage == stage)
            .count();
        log.requests.push(Asked {
            stage,
            text: format!("{request:?}"),
            thread: thread::current().id(),
        });
        self.arrived.notify_all();
        Some(before)
    }

    /// Wait until all of these have been asked for, giving up long after a fair chance.
    fn wait(&self, stages: &[GenerationStage]) -> Result<MutexGuard<'_, Log>> {
        let (log, clock) = self
            .arrived
            .wait_timeout_while(self.log(), Duration::from_secs(60), |log| {
                stages
                    .iter()
                    .any(|stage| log.requests.iter().all(|asked| asked.stage != *stage))
            })
            .expect("the request log must stay available");
        if clock.timed_out() {
            bail!("not all of {stages:?} were asked for while an answer was held back");
        }
        Ok(log)
    }

    fn reply(&self, request: ModelRequest) -> VisualResult<ModelReply> {
        let stage = match &request {
            ModelRequest::Text { stage, .. } => *stage,
            ModelRequest::Image { .. } => GenerationStage::Picture,
            ModelRequest::Speech { .. } => GenerationStage::Speech,
        };
        let Some(before) = self.admit(stage, &request) else {
            return Err(VisualFailure::NotSent);
        };
        let output = match (self.plan)(stage, before) {
            Turn::Answer => super::plugged_parts::answer(request)?,
            Turn::After(stages) => {
                drop(self.wait(stages)?);
                super::plugged_parts::answer(request)?
            }
            Turn::Say(value) => ModelOutput::Text {
                text: value.to_string(),
                truncated: false,
            },
            Turn::Silence => ModelOutput::Text {
                text: String::new(),
                truncated: false,
            },
            Turn::Refuse => ModelOutput::Refused,
            Turn::Fail => return Err(anyhow!("the line to {stage:?} went dead").into()),
            Turn::Stop(stages) => {
                self.wait(stages)?.stopped = true;
                return Err(VisualFailure::NotSent);
            }
        };
        Ok(ModelReply::new(
            output,
            CostRecord::new(
                format!("studio/{stage:?}"),
                1,
                73,
                19,
                92,
                GenerationCost::from_nanos(391),
            ),
        ))
    }
}

impl ModelProvider for Studio {
    fn generate(&self, request: ModelRequest) -> Result<ModelReply> {
        Ok(self.reply(request)?)
    }

    fn generate_visual(&self, request: ModelRequest) -> VisualResult<ModelReply> {
        self.reply(request)
    }
}

impl GenerationControl for Studio {
    fn allows(&self, _card: usize) -> bool {
        true
    }

    fn paused(&self) -> bool {
        self.log().stopped
    }
}

/// Keeps every bill it is handed, except those of the one artifact it was told to refuse.
struct Books {
    refused: Option<Artifact>,
    bills: Mutex<Vec<(GenerationScope, u64)>>,
}

impl Books {
    fn refusing(refused: Option<Artifact>) -> Self {
        Self {
            refused,
            bills: Mutex::default(),
        }
    }

    fn bills(&self) -> Vec<(GenerationScope, u64)> {
        self.bills
            .lock()
            .expect("the books must stay available")
            .clone()
    }

    fn total(&self) -> u64 {
        self.bills().iter().map(|(_, price)| price).sum()
    }
}

impl GenerationCostLedger for Books {
    fn record(&self, scope: GenerationScope, usage: &CostRecord) -> Result<()> {
        if let GenerationScope::Card { artifact, .. } = scope
            && Some(artifact) == self.refused
        {
            bail!("the books are closed for {artifact:?}");
        }
        self.bills
            .lock()
            .expect("the books must stay available")
            .push((scope, usage.cost().nanos()));
        Ok(())
    }
}

/// One job with its folder, its studio, and its books.
struct Job {
    folder: TempDir,
    studio: Arc<Studio>,
    books: Arc<Books>,
}

impl Job {
    fn new(plan: Plan) -> Self {
        Self::within(
            tempdir().expect("a job must have a folder"),
            plan,
            Books::refusing(None),
        )
    }

    fn within(folder: TempDir, plan: Plan, books: Books) -> Self {
        Self {
            folder,
            studio: Arc::new(Studio::playing(plan)),
            books: Arc::new(books),
        }
    }

    fn workflow(&self, parts: Parts) -> impl CardProduction {
        kamishibai::models::workflow(
            self.studio.clone(),
            parts,
            "pace-v1",
            self.folder.path().join("cache"),
            self.folder.path().join("output"),
            Some(self.books.clone()),
        )
        .expect("the studio must compose a workflow")
    }

    /// Take a run up to its end or to the moment the studio stops it.
    fn drive(&self, run: &mut GenerationRun, workflow: &impl CardProduction) {
        while run
            .advance_in(workflow, &*self.studio)
            .expect("every step must settle")
            .is_some()
        {}
    }

    /// Take these cards as far as they go and keep what was reported on the way.
    fn finish(&self, drafts: Vec<CardDraft>, parts: Parts) -> (Vec<Step>, Vec<CardDraft>) {
        let workflow = self.workflow(parts);
        let mut run = GenerationRun::new(drafts).expect("the job must start");
        let mut steps = Vec::new();
        while let Some(step) = run.advance(&workflow).expect("every step must settle") {
            steps.push(step.into_parts());
        }
        (steps, run.into_drafts())
    }
}

fn card(understanding: &str) -> CardDraft {
    CardDraft::new("mèo", understanding, LanguagePair::new("VI", "EN"))
}

/// Only the voice and the scene start early.
fn early_media() -> Pace {
    Pace::in_turn().with_early_media()
}

/// Only the checks of a picture go at once.
fn concurrent_checks() -> Pace {
    Pace::in_turn().with_concurrent_checks()
}

/// Every pace at which something overlaps: each overlap alone, then both.
fn overlaps() -> [Pace; 3] {
    [
        early_media(),
        concurrent_checks(),
        early_media().with_concurrent_checks(),
    ]
}

fn stock(pace: Pace) -> Parts {
    Parts::default().with_pace(pace)
}

fn plugged(pace: Pace) -> Parts {
    Parts::new(super::plugged_parts::look(), Arc::new(EmbeddedPrompts)).with_pace(pace)
}

/// Name every slot of a card in the order its steps run.
fn slots(draft: &CardDraft) -> [&ArtifactSlot; 4] {
    let artifacts = draft.artifacts();
    [
        artifacts.meta(),
        artifacts.sound(),
        artifacts.scene(),
        artifacts.picture(),
    ]
}

fn attempts(drafts: &[CardDraft]) -> Vec<u8> {
    drafts
        .iter()
        .flat_map(slots)
        .map(|slot| slot.tally().done())
        .collect()
}

fn spent(drafts: &[CardDraft]) -> u64 {
    drafts
        .iter()
        .filter_map(|draft| draft.artifacts().cost())
        .map(|cost| cost.nanos())
        .sum()
}

fn failures(steps: Vec<Step>) -> Vec<String> {
    steps
        .into_iter()
        .filter_map(|(_, artifact, _, error)| error.map(|error| format!("{artifact:?}: {error}")))
        .collect()
}

/// Tell what a caller sees of a finished job, wherever its folder was.
fn outcome(plan: Plan, cards: &[&str], parts: Parts) -> (Vec<Step>, Value, Vec<String>) {
    let job = Job::new(plan);
    let (steps, drafts) = job.finish(cards.iter().map(|sense| card(sense)).collect(), parts);
    let folder = job
        .folder
        .path()
        .file_name()
        .and_then(OsStr::to_str)
        .expect("the job folder must have a readable name");
    let steps = steps
        .into_iter()
        .map(|(card, artifact, event, error)| {
            let error = error.map(|error| error.replace(folder, "job"));
            (card, artifact, event, error)
        })
        .collect();
    let drafts = serde_json::to_string(&drafts)
        .expect("finished cards must serialize")
        .replace(folder, "job");
    let mut bills = job
        .books
        .bills()
        .iter()
        .map(|bill| format!("{bill:?}"))
        .collect::<Vec<_>>();
    bills.sort();
    (
        steps,
        serde_json::from_str(&drafts).expect("finished cards must decode"),
        bills,
    )
}

/// Leave every price out of finished cards.
fn priceless(value: Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .into_iter()
            .filter(|(name, _)| name != "cost")
            .map(|(name, field)| (name, priceless(field)))
            .collect(),
        Value::Array(items) => items.into_iter().map(priceless).collect(),
        plain => plain,
    }
}

/// Everything is answered at once.
fn calm(_stage: GenerationStage, _before: usize) -> Turn {
    Turn::Answer
}

/// The first voice is not a voice and the first scene is refused.
fn rough(stage: GenerationStage, before: usize) -> Turn {
    match (stage, before) {
        (GenerationStage::Speech, 0) => Turn::Say(json!("no voice")),
        (GenerationStage::Scene, 0) => Turn::Refuse,
        _ => Turn::Answer,
    }
}

/// Neither a voice nor a scene ever comes out.
fn hopeless(stage: GenerationStage, _before: usize) -> Turn {
    match stage {
        GenerationStage::Speech | GenerationStage::Features => Turn::Refuse,
        _ => Turn::Answer,
    }
}

/// The first picture gives the word away.
fn careless(stage: GenerationStage, before: usize) -> Turn {
    match (stage, before) {
        (GenerationStage::Recall, 0) => Turn::Say(json!({
            "decision": "REJECT",
            "evidence": [{"reading": "mèo", "location": "upper sign", "kind": "FOCUS"}],
            "literal_writing_present": true,
            "literal_evidence": [{
                "description": "the word mèo", "location": "upper sign", "kind": "WRITING"
            }],
            "page_frame": "FRAMED",
            "reason": "The hidden answer is visible"
        })),
        _ => Turn::Answer,
    }
}

/// The later checks of the first pictures say nothing a reader could use.
fn blind(stage: GenerationStage, before: usize) -> Turn {
    match (stage, before) {
        (GenerationStage::Zoom, 0) | (GenerationStage::Fidelity, 1) => {
            Turn::Say(json!("no verdict"))
        }
        _ => Turn::Answer,
    }
}

/// The first explanation is lost on the way.
fn interrupted(stage: GenerationStage, before: usize) -> Turn {
    match (stage, before) {
        (GenerationStage::Explanation, 0) => Turn::Fail,
        _ => Turn::Answer,
    }
}

#[test]
fn scene_cannot_wait_for_the_explanation() {
    let job = Job::new(|stage, before| match (stage, before) {
        (GenerationStage::Explanation, 0) => {
            Turn::After(&[GenerationStage::Speech, GenerationStage::Scene])
        }
        _ => Turn::Answer,
    });
    let (steps, _) = job.finish(vec![card("a cat")], stock(early_media()));
    assert_eq!(
        failures(steps),
        Vec::<String>::new(),
        "the voice or the scene was not asked for until the explanation was written"
    );
}

#[test]
fn picture_checks_cannot_wait_for_each_other() {
    let job = Job::new(|stage, before| match (stage, before) {
        (GenerationStage::Recall, 0) => {
            Turn::After(&[GenerationStage::Fidelity, GenerationStage::Zoom])
        }
        (GenerationStage::Fidelity, 0) => {
            Turn::After(&[GenerationStage::Recall, GenerationStage::Zoom])
        }
        (GenerationStage::Zoom, 0) => {
            Turn::After(&[GenerationStage::Recall, GenerationStage::Fidelity])
        }
        _ => Turn::Answer,
    });
    let (steps, _) = job.finish(vec![card("a cat")], stock(concurrent_checks()));
    assert_eq!(
        failures(steps),
        Vec::<String>::new(),
        "one check of a drawn picture was not asked for until another had answered"
    );
}

#[test]
fn the_default_pace_cannot_send_a_request_past_the_callers_thread() {
    let job = Job::new(calm);
    job.finish(vec![card("a cat")], Parts::default());
    assert_eq!(
        job.studio.strayed(),
        BTreeSet::new(),
        "an application that chose no pace got requests from several threads"
    );
}

#[test]
fn one_overlap_cannot_bring_the_other_along() {
    let media = [
        GenerationStage::Speech,
        GenerationStage::Features,
        GenerationStage::Scene,
    ];
    let checks = [
        GenerationStage::Recall,
        GenerationStage::Fidelity,
        GenerationStage::Zoom,
    ];
    let [early, concurrent, both] = overlaps();
    let strayed = [Pace::in_turn(), early, concurrent, both].map(|pace| {
        let job = Job::new(calm);
        job.finish(vec![card("a cat")], stock(pace));
        job.studio.strayed()
    });
    assert_eq!(
        strayed,
        [
            BTreeSet::new(),
            BTreeSet::from(media),
            BTreeSet::from(checks),
            media.into_iter().chain(checks).collect(),
        ],
        "an overlap nobody chose was switched on, or one that was chosen stayed in turn"
    );
}

#[test]
fn overlapping_steps_cannot_change_a_card_or_its_bill() {
    let told = |pace| {
        [
            outcome(calm, &["a cat", "a tomcat"], stock(pace)),
            outcome(rough, &["a cat"], stock(pace)),
            outcome(hopeless, &["a cat"], stock(pace)),
        ]
    };
    let ordinary = told(Pace::in_turn());
    assert_eq!(
        overlaps().map(told).each_ref(),
        [&ordinary; 3],
        "a card came out differently, or was billed differently, because its steps overlapped"
    );
}

#[test]
fn overlapping_steps_cannot_change_a_card_whose_early_work_is_thrown_away() {
    let told = |pace| {
        [careless, blind, interrupted].map(|plan: Plan| {
            let (steps, drafts, _) = outcome(plan, &["a cat"], stock(pace));
            (steps, priceless(drafts))
        })
    };
    let ordinary = told(Pace::in_turn());
    assert_eq!(
        overlaps().map(told).each_ref(),
        [&ordinary; 3],
        "a rejected picture or a lost explanation ended differently because the steps overlapped"
    );
}

#[test]
fn an_early_scene_nobody_could_use_cannot_leave_an_extra_attempt() {
    let told = |pace| {
        let plans: [Plan; 4] = [
            |stage, _| match stage {
                GenerationStage::Features => Turn::Say(json!("no plan")),
                _ => Turn::Answer,
            },
            |stage, _| match stage {
                GenerationStage::Features => Turn::Silence,
                _ => Turn::Answer,
            },
            |stage, _| match stage {
                GenerationStage::Scene => Turn::Say(json!("no scene")),
                _ => Turn::Answer,
            },
            |stage, _| match stage {
                GenerationStage::Scene => Turn::Silence,
                _ => Turn::Answer,
            },
        ];
        plans.map(|plan| outcome(plan, &["a cat"], stock(pace)))
    };
    let ordinary = told(Pace::in_turn());
    assert_eq!(
        overlaps().map(told).each_ref(),
        [&ordinary; 3],
        "a scene that came back unusable ahead of its turn was not counted, billed, or explained"
    );
}

#[test]
fn overlapping_steps_cannot_change_a_card_made_with_plugged_parts() {
    let told = |pace| {
        [
            outcome(calm, &["a cat"], plugged(pace)),
            outcome(rough, &["a cat"], plugged(pace)),
        ]
    };
    let ordinary = told(Pace::in_turn());
    assert_eq!(
        overlaps().map(told).each_ref(),
        [&ordinary; 3],
        "a plugged style or gentle world gave another card because the steps overlapped"
    );
}

#[test]
fn overlapping_steps_cannot_change_a_byte_of_a_request() {
    let told = |pace| {
        let job = Job::new(calm);
        job.finish(vec![card("a cat"), card("a tomcat")], stock(pace));
        [
            GenerationStage::Metadata,
            GenerationStage::Phonetics,
            GenerationStage::Explanation,
            GenerationStage::Speech,
            GenerationStage::Features,
            GenerationStage::Scene,
            GenerationStage::Picture,
            GenerationStage::Text,
            GenerationStage::Recall,
            GenerationStage::Fidelity,
            GenerationStage::Zoom,
        ]
        .map(|stage| job.studio.asked(stage))
    };
    let ordinary = told(Pace::in_turn());
    assert_eq!(
        overlaps().map(told).each_ref(),
        [&ordinary; 3],
        "a model was asked for something else because the steps overlapped"
    );
}

#[test]
fn a_lost_explanation_cannot_change_what_is_asked_of_the_voice_and_the_scene() {
    let told = |plan: Plan, pace| {
        let job = Job::new(plan);
        job.finish(vec![card("a cat")], stock(pace));
        [
            GenerationStage::Speech,
            GenerationStage::Features,
            GenerationStage::Scene,
        ]
        .map(|stage| job.studio.asked(stage))
    };
    assert_eq!(
        told(interrupted, early_media()),
        told(calm, Pace::in_turn()).map(|requests| [requests.clone(), requests].concat()),
        "a request bought ahead could not be recognized when its turn came after a retry"
    );
}

#[test]
fn a_stop_amid_overlapping_steps_cannot_spend_an_attempt_or_lose_a_bill() {
    let job = Job::new(|stage, before| match (stage, before) {
        (GenerationStage::Explanation, 0) => {
            Turn::Stop(&[GenerationStage::Speech, GenerationStage::Scene])
        }
        (GenerationStage::Scene, 0) => {
            Turn::Stop(&[GenerationStage::Speech, GenerationStage::Explanation])
        }
        _ => Turn::Answer,
    });
    let workflow = job.workflow(stock(early_media()));
    let mut run = GenerationRun::new(vec![card("a cat")]).expect("the job must start");
    let idle = run
        .advance_in(&workflow, &*job.studio)
        .expect("a stop must settle")
        .is_none();
    let halted = (idle, attempts(run.drafts()), spent(run.drafts()));
    job.studio.resume();
    job.drive(&mut run, &workflow);
    assert_eq!(
        (
            halted,
            run.drafts().iter().all(|card| card.artifacts().all_ready()),
            attempts(run.drafts()),
            spent(run.drafts()),
        ),
        (
            (true, vec![0; 4], 4 * 391),
            true,
            vec![0; 4],
            job.books.total(),
        ),
        "a stop while the text, the voice, and the scene were in flight cost an attempt or money"
    );
}

#[test]
fn a_stop_amid_concurrent_checks_cannot_spend_an_attempt_or_a_drawn_picture() {
    let job = Job::new(|stage, before| match (stage, before) {
        (GenerationStage::Fidelity, 0) => {
            Turn::Stop(&[GenerationStage::Recall, GenerationStage::Zoom])
        }
        _ => Turn::Answer,
    });
    let workflow = job.workflow(stock(concurrent_checks()));
    let mut run = GenerationRun::new(vec![card("a cat")]).expect("the job must start");
    job.drive(&mut run, &workflow);
    let halted = (
        job.studio.paused(),
        attempts(run.drafts()),
        spent(run.drafts()) == job.books.total(),
    );
    job.studio.resume();
    job.drive(&mut run, &workflow);
    let asked = [
        GenerationStage::Picture,
        GenerationStage::Recall,
        GenerationStage::Fidelity,
        GenerationStage::Zoom,
    ]
    .map(|stage| job.studio.asked(stage).len());
    assert_eq!(
        (
            halted,
            run.drafts().iter().all(|card| card.artifacts().all_ready()),
            attempts(run.drafts()),
            asked,
            spent(run.drafts()),
        ),
        (
            (true, vec![0; 4], true),
            true,
            vec![0; 4],
            [1, 2, 2, 2],
            job.books.total(),
        ),
        "a stop while the checks of a picture were in flight cost an attempt, a bill, or the picture"
    );
}

#[test]
fn a_stop_cannot_hide_a_bill_the_books_refused_ahead() {
    let job = Job::within(
        tempdir().expect("a job must have a folder"),
        |stage, before| match (stage, before) {
            (GenerationStage::Explanation, 0) => Turn::Stop(&[GenerationStage::Speech]),
            _ => Turn::Answer,
        },
        Books::refusing(Some(Artifact::Sound)),
    );
    let workflow = job.workflow(stock(early_media()));
    let control = &*job.studio;
    let mut run = GenerationRun::new(vec![card("a cat")]).expect("the job must start");
    let refused = run.advance_in(&workflow, control).is_err();
    let voice = run.drafts()[0]
        .artifacts()
        .sound()
        .cost()
        .map(|cost| cost.nanos());
    assert_eq!(
        (refused, attempts(run.drafts()), voice),
        (true, vec![0; 4], Some(391)),
        "a bill the books refused passed for an ordinary stop, cost an attempt, or was forgotten"
    );
}

#[test]
fn a_dead_line_to_an_early_voice_cannot_cost_it_an_attempt() {
    let job = Job::new(|stage, before| match (stage, before) {
        (GenerationStage::Speech, 0) => Turn::Fail,
        _ => Turn::Answer,
    });
    let (steps, drafts) = job.finish(vec![card("a cat")], stock(early_media()));
    assert_eq!(
        (
            failures(steps),
            attempts(&drafts),
            job.studio.asked(GenerationStage::Speech).len(),
        ),
        (Vec::new(), vec![0; 4], 2),
        "a voice nobody answered ahead of its turn was not simply asked for again in it"
    );
}

#[test]
fn a_text_that_keeps_failing_cannot_pay_for_early_media_twice() {
    let job = Job::new(|stage, _| match stage {
        GenerationStage::Explanation => Turn::Fail,
        _ => Turn::Answer,
    });
    let (steps, drafts) = job.finish(vec![card("a cat")], stock(early_media()));
    let bought = [
        GenerationStage::Speech,
        GenerationStage::Features,
        GenerationStage::Scene,
    ]
    .map(|stage| job.studio.asked(stage).len());
    assert_eq!(
        (steps.len(), bought, spent(&drafts)),
        (4, [1; 3], job.books.total()),
        "a card without a text kept buying media for it or lost sight of what it had bought"
    );
}

#[test]
fn a_new_workflow_cannot_buy_again_what_was_finished_ahead() {
    let job = Job::new(calm);
    let mut run = GenerationRun::new(vec![card("a cat")]).expect("the job must start");
    while run
        .advance(&job.workflow(stock(early_media())))
        .expect("every step must settle")
        .is_some()
    {}
    let bought = [
        GenerationStage::Speech,
        GenerationStage::Features,
        GenerationStage::Scene,
    ]
    .map(|stage| job.studio.asked(stage).len());
    assert_eq!(
        (
            run.drafts().iter().all(|card| card.artifacts().all_ready()),
            bought,
            spent(run.drafts()),
        ),
        (true, [1; 3], job.books.total()),
        "an application that composes a workflow for every step paid twice for one voice or scene"
    );
}

#[test]
fn media_made_ahead_for_a_dropped_sentence_cannot_reach_the_card() {
    let job = Job::new(|stage, before| match (stage, before) {
        (GenerationStage::Metadata, 1) => Turn::Say(json!({
            "pronunciation": "mɛw", "transcription": "kɔn mɛw tʰɯk zəj",
            "meaning": "a cat", "importance": 5,
            "source_sentence": "The cat wakes up under the chair", "source_highlight": "cat",
            "source_hint": "A furry household animal", "source_context": "A concrete animal noun",
            "target_sentence": "Con mèo thức dậy dưới ghế",
            "labels": {"register": "neutral", "level": "a1", "type": "statement", "approx": []}
        })),
        (GenerationStage::Explanation, 0) => Turn::Fail,
        _ => Turn::Answer,
    });
    let (_, drafts) = job.finish(vec![card("a cat")], stock(early_media()));
    let current = [
        GenerationStage::Speech,
        GenerationStage::Features,
        GenerationStage::Scene,
    ]
    .map(|stage| {
        job.studio
            .asked(stage)
            .iter()
            .map(|request| request.contains("Con mèo thức dậy dưới ghế"))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        (
            drafts.iter().all(|card| card.artifacts().all_ready()),
            current,
        ),
        (
            true,
            [vec![false, true], vec![false, true], vec![false, true]]
        ),
        "a card kept the voice or the scene of a sentence it no longer has"
    );
}

#[test]
fn a_new_version_that_fails_cannot_cost_a_card_its_finished_media() {
    let first = Job::new(calm);
    let (_, finished) = first.finish(vec![card("a cat")], stock(early_media()));
    let second = Job::within(
        first.folder,
        |stage, _| match stage {
            GenerationStage::Metadata => Turn::Say(json!({
                "pronunciation": "mɛw", "transcription": "kɔn mɛw tʰɯk zəj",
                "meaning": "a cat", "importance": 5,
                "source_sentence": "The cat wakes up under the chair", "source_highlight": "cat",
                "source_hint": "A furry household animal",
                "source_context": "A concrete animal noun",
                "target_sentence": "Con mèo thức dậy dưới ghế",
                "labels": {"register": "neutral", "level": "b1", "type": "statement", "approx": []}
            })),
            GenerationStage::Explanation => Turn::Fail,
            _ => Turn::Answer,
        },
        Books::refusing(None),
    );
    let harder = SentenceLabelSelection::empty().choosing(SentenceAxis::Level, 2);
    second.finish(
        vec![card("a cat").requesting_meta(harder)],
        stock(early_media()),
    );
    let kept = finished
        .iter()
        .flat_map(slots)
        .filter_map(ArtifactSlot::file)
        .filter(|file| file.path().is_file())
        .count();
    assert_eq!(
        (
            second.studio.asked(GenerationStage::Explanation).len(),
            second.studio.asked(GenerationStage::Speech).len(),
            kept,
        ),
        (4, 0, 4),
        "a new version threw the finished media away before its own text was ready"
    );
}
