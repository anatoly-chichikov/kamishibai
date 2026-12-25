//! Adapts Gemini to scene, image, speech, literal-text, and recall ports.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use anyhow::{Result, bail};
use image::GrayImage;

use super::cost_accounting::CostRecorder;
use super::joined;
use crate::gemini::{GeminiClient, HttpTransport, Transport};
use crate::generation::manga::{
    FidelityCheck, FidelityReview, ImageSource, LiteralZoomCheck, LiteralZoomReview, RecallCard,
    RecallJudge, RecallReview, TextCheck, TextDetector, TextJudge, TextReview, TextReviewGate,
    literal_zoom_crops,
};
use crate::generation::{SceneMode, SceneSource, Speaker, VisualResult};
use crate::languages::{LanguageProfile, TextGate};
use crate::models::Pace;
use crate::session::CostRecord;

#[derive(Clone)]
/// Adapts metered Gemini calls to scene, image, and speech ports.
pub(super) struct MeteredGemini {
    client: GeminiClient<HttpTransport>,
    costs: CostRecorder,
}

impl MeteredGemini {
    /// Bind a Gemini client to one artifact cost recorder.
    pub(super) fn new(client: GeminiClient<HttpTransport>, costs: CostRecorder) -> Self {
        Self { client, costs }
    }
}

impl SceneSource for MeteredGemini {
    fn scene(
        &self,
        language: &str,
        term: &str,
        sentence: &str,
        target: &str,
        attempt: u8,
        mode: SceneMode,
    ) -> VisualResult<serde_json::Value> {
        self.client
            .scene_observed(language, term, sentence, target, (attempt, mode), |cost| {
                self.costs.push(cost)
            })
    }
}

impl ImageSource for MeteredGemini {
    fn image(&self, prompt: &str) -> VisualResult<Vec<u8>> {
        self.client
            .image_observed(prompt, |cost| self.costs.push(cost))
    }
}

impl Speaker for MeteredGemini {
    fn speech(&self, prompt: &str, text: &str) -> Result<Vec<u8>> {
        self.client
            .speech_observed(prompt, text, |cost| self.costs.push(cost))
    }
}

#[derive(Clone)]
/// Uses Gemini to judge whether an image preserves the recall contract.
pub(super) struct GeminiRecall<T = HttpTransport> {
    client: GeminiClient<T>,
    card: RecallCard,
    costs: CostRecorder,
}

impl<T> GeminiRecall<T> {
    /// Bind Gemini, the recall contract, and its picture cost recorder.
    pub(super) fn new(client: GeminiClient<T>, card: RecallCard, costs: CostRecorder) -> Self {
        Self {
            client,
            card,
            costs,
        }
    }

    fn inspection<'a>(
        &'a self,
        scene: &'a serde_json::Value,
        image: &'a [u8],
    ) -> Inspection<'a, T> {
        Inspection {
            client: &self.client,
            card: &self.card,
            scene,
            image,
        }
    }

    /// Record every bill until the last check is done, and return the first that could not be.
    fn keep_books(&self, bills: Receiver<Bill>) -> Result<()> {
        bills
            .into_iter()
            .map(|bill| {
                let recorded = self.costs.push(bill.cost);
                let _ = bill.receipt.send(recorded.is_ok());
                recorded
            })
            .reduce(Result::and)
            .unwrap_or(Ok(()))
    }
}

impl<T> GeminiRecall<T>
where
    T: Transport + Sync,
{
    /// Run all three checks at once and read their verdicts as if each had waited for the last.
    ///
    /// Bills are recorded by the calling thread alone, and a check goes on only after its bill
    /// is recorded. An unrecorded bill fails the review whatever the verdicts say.
    fn review_together(&self, scene: &serde_json::Value, image: &[u8]) -> Result<RecallReview> {
        let inspection = &self.inspection(scene, image);
        thread::scope(|scope| {
            let (books, bills) = channel();
            let [recalled, compared, enlarged] = [books.clone(), books.clone(), books];
            let recall = scope.spawn(move || inspection.recall(|cost| paid(&recalled, cost)));
            let fidelity = scope.spawn(move || inspection.fidelity(|cost| paid(&compared, cost)));
            let zoom = scope.spawn(move || inspection.zoom(|cost| paid(&enlarged, cost)));
            self.keep_books(bills)?;
            verdict(joined(recall), || joined(fidelity), || joined(zoom))
        })
    }
}

impl<T> RecallJudge for GeminiRecall<T>
where
    T: Transport,
{
    fn review(&self, scene: &serde_json::Value, image: &[u8]) -> Result<RecallReview> {
        let inspection = self.inspection(scene, image);
        verdict(
            inspection.recall(|cost| self.costs.push(cost)),
            || inspection.fidelity(|cost| self.costs.push(cost)),
            || inspection.zoom(|cost| self.costs.push(cost)),
        )
    }
}

/// Runs the three checks of a picture in turn or side by side, as the application chose.
pub(super) struct PacedRecall {
    judge: GeminiRecall,
    pace: Pace,
}

impl PacedRecall {
    /// Bind a recall judge to the pace of its workflow.
    pub(super) fn new(judge: GeminiRecall, pace: Pace) -> Self {
        Self { judge, pace }
    }
}

impl RecallJudge for PacedRecall {
    fn review(&self, scene: &serde_json::Value, image: &[u8]) -> Result<RecallReview> {
        if self.pace.runs_checks_together() {
            self.judge.review_together(scene, image)
        } else {
            self.judge.review(scene, image)
        }
    }
}

/// One drawn picture with everything its three checks look at.
struct Inspection<'a, T> {
    client: &'a GeminiClient<T>,
    card: &'a RecallCard,
    scene: &'a serde_json::Value,
    image: &'a [u8],
}

impl<T> Inspection<'_, T>
where
    T: Transport,
{
    /// Look for the hidden answer in the whole picture.
    fn recall(&self, observe: impl FnMut(CostRecord) -> Result<()>) -> Result<RecallReview> {
        self.client.review_recall_observed(
            self.card,
            self.scene,
            image_mime(self.image)?,
            self.image,
            observe,
        )
    }

    /// Compare the whole picture with what its scene promised.
    fn fidelity(&self, observe: impl FnMut(CostRecord) -> Result<()>) -> Result<FidelityReview> {
        self.client.review_fidelity_observed(
            &FidelityCheck::new(self.scene)?,
            image_mime(self.image)?,
            self.image,
            observe,
        )
    }

    /// Look for writing in the enlarged parts of the picture.
    fn zoom(&self, observe: impl FnMut(CostRecord) -> Result<()>) -> Result<LiteralZoomReview> {
        self.client.review_literal_zoom_observed(
            &LiteralZoomCheck::new(),
            literal_zoom_crops(self.image)?.as_slice(),
            observe,
        )
    }
}

/// Read the checks in their order, turning to the next one only while the picture still passes.
fn verdict(
    recall: Result<RecallReview>,
    fidelity: impl FnOnce() -> Result<FidelityReview>,
    zoom: impl FnOnce() -> Result<LiteralZoomReview>,
) -> Result<RecallReview> {
    let review = recall?;
    let review = if review.needs_fidelity() {
        review.merged_fidelity(fidelity()?)?
    } else {
        review
    };
    if !review.needs_zoom() {
        return Ok(review);
    }
    review.merged_zoom(zoom()?)
}

/// The price of one answer on its way to the books, with the way back for a receipt.
struct Bill {
    cost: CostRecord,
    receipt: Sender<bool>,
}

/// Hand one bill to the thread that keeps the books and wait until it is recorded.
fn paid(books: &Sender<Bill>, cost: CostRecord) -> Result<()> {
    let (receipt, recorded) = channel();
    if books.send(Bill { cost, receipt }).is_err() || !recorded.recv().unwrap_or(false) {
        bail!("spend of a picture check was not recorded");
    }
    Ok(())
}

#[derive(Clone)]
/// Uses Gemini vision to judge literal writing without OCR.
pub(super) struct GeminiText {
    client: GeminiClient<HttpTransport>,
    check: TextCheck,
    costs: CostRecorder,
}

impl GeminiText {
    /// Bind Gemini, one target language, and its picture cost recorder.
    pub(super) fn new(
        client: GeminiClient<HttpTransport>,
        check: TextCheck,
        costs: CostRecorder,
    ) -> Self {
        Self {
            client,
            check,
            costs,
        }
    }
}

impl TextJudge for GeminiText {
    fn gate(&self) -> TextReviewGate {
        TextReviewGate::LlmJudge
    }

    fn review(&self, image: &[u8], _grayscale: &GrayImage) -> Result<TextReview> {
        self.client
            .review_text_observed(&self.check, image_mime(image)?, image, |cost| {
                self.costs.push(cost)
            })
    }
}

/// Production literal-writing gate selected from one language profile.
pub(super) enum GeminiTextGate {
    /// Detect literal writing with the profile's PP-OCRv5 bundle.
    Ocr(TextDetector),
    /// Detect literal writing directly with Gemini vision.
    LlmJudge(Box<GeminiText>),
}

impl GeminiTextGate {
    /// Compose the language-declared text gate without provider or model initialization.
    pub(super) fn new(
        language: &LanguageProfile,
        cache: PathBuf,
        client: GeminiClient<HttpTransport>,
        costs: CostRecorder,
        output: crate::generation::manga::NativeOutput,
    ) -> Self {
        match language.text_gate {
            TextGate::Ocr(model) => Self::Ocr(TextDetector::from_output(60, model, cache, output)),
            TextGate::LlmJudge => Self::LlmJudge(Box::new(GeminiText::new(
                client,
                TextCheck::new(language.prompt.clone()),
                costs,
            ))),
        }
    }

    #[cfg(test)]
    /// Return the configured OCR bundle, or absence for the direct LLM route.
    pub(super) fn ocr_model(&self) -> Option<crate::languages::OcrModel> {
        match self {
            Self::Ocr(detector) => Some(detector.model()),
            Self::LlmJudge(_) => None,
        }
    }
}

impl TextJudge for GeminiTextGate {
    fn gate(&self) -> TextReviewGate {
        match self {
            Self::Ocr(judge) => judge.gate(),
            Self::LlmJudge(judge) => judge.gate(),
        }
    }

    fn review(&self, image: &[u8], grayscale: &GrayImage) -> Result<TextReview> {
        match self {
            Self::Ocr(judge) => judge.review(image, grayscale),
            Self::LlmJudge(judge) => judge.review(image, grayscale),
        }
    }
}

fn image_mime(image: &[u8]) -> Result<&'static str> {
    match image::guess_format(image)? {
        image::ImageFormat::Jpeg => Ok("image/jpeg"),
        image::ImageFormat::Png => Ok("image/png"),
        image::ImageFormat::WebP => Ok("image/webp"),
        image::ImageFormat::Gif => Ok("image/gif"),
        format => bail!("unsupported vision-review image format {format:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::rc::Rc;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use image::{DynamicImage, GrayImage, ImageFormat, Luma};
    use serde_json::{Value, json};
    use tempfile::tempdir;

    use super::*;
    use crate::application::{GenerationCostLedger, GenerationScope};
    use crate::gemini::{EmbeddedPrompts, GeminiProfile, Transport, TransportResponse};
    use crate::generation::artifact_cache::Cache;
    use crate::generation::card_production::cost_accounting::{
        SlotCostAttribution, load_cost_record,
    };
    use crate::generation::manga::{HiddenRecall, ShownRecall};
    use crate::languages::{OcrModel, catalog};
    use crate::models::{
        GenerationStage, Look, ModelOutput, ModelProvider, ModelReply, ModelRequest,
    };
    use crate::session::{Artifact, GenerationCost, StateFailure};

    #[derive(Clone, Debug)]
    struct ScriptedTransport {
        requests: Rc<RefCell<Vec<Value>>>,
        responses: Rc<RefCell<VecDeque<TransportResponse>>>,
    }

    impl ScriptedTransport {
        fn new(responses: Vec<Value>) -> Self {
            Self {
                requests: Rc::new(RefCell::new(Vec::new())),
                responses: Rc::new(RefCell::new(
                    responses.into_iter().map(response).collect::<VecDeque<_>>(),
                )),
            }
        }
    }

    impl Transport for ScriptedTransport {
        fn post(&self, _url: &str, _key: &str, body: &str) -> Result<TransportResponse> {
            self.requests.borrow_mut().push(serde_json::from_str(body)?);
            self.responses
                .borrow_mut()
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("scripted recall response queue is empty"))
        }
    }

    fn response(value: Value) -> TransportResponse {
        TransportResponse {
            status: 200,
            body: json!({
                "candidates": [{"content": {"parts": [{"text": value.to_string()}]}}],
                "usageMetadata": {
                    "promptTokenCount": 100,
                    "candidatesTokenCount": 20,
                    "totalTokenCount": 120
                }
            })
            .to_string(),
        }
    }

    fn recall_card() -> RecallCard {
        RecallCard::new(
            ShownRecall::new("Hindi", "यह केवल दिखाया गया वाक्य है।", "दिखाया", "एक दृश्य संकेत"),
            HiddenRecall::new(
                "English",
                "misunderstanding",
                "They had a misunderstanding.",
            ),
        )
    }

    fn recall_scene() -> Value {
        json!({
            "manga_panel": {
                "semantic_spine": {
                    "literal_event": "two people misunderstand one another",
                    "semantic_focus": "a failed exchange",
                    "visual_relation": "opposition",
                    "metaphor": {"literal_anchor": "two confused people"}
                },
                "panels": [{
                    "id": "p1",
                    "semantic_job": "show both people reacting to the failed exchange",
                    "shot_contract": {"visible_anchor": "two confused people facing one another"},
                    "scene": {"subjects": [{
                        "id": "first_person",
                        "figure": "one person",
                        "pose": "facing the other person",
                        "expression": "confused"
                    }, {
                        "id": "second_person",
                        "figure": "another person",
                        "pose": "facing the first person",
                        "expression": "confused"
                    }]}
                }]
            }
        })
    }

    fn source_png() -> Vec<u8> {
        let mut image = GrayImage::from_pixel(1024, 1024, Luma([255]));
        for y in [674, 679, 684, 689] {
            for x in 430..462 {
                image.put_pixel(x, y, Luma([0]));
            }
        }
        let mut encoded = Cursor::new(Vec::new());
        DynamicImage::ImageLuma8(image)
            .write_to(&mut encoded, ImageFormat::Png)
            .expect("synthetic recall image must encode");
        encoded.into_inner()
    }

    /// Answers recall, fidelity, and zoom from a script once enough of them have asked.
    struct Inspectors {
        answers: [Value; 3],
        quorum: usize,
        asked: Mutex<usize>,
        arrived: Condvar,
    }

    impl Inspectors {
        fn new(answers: [Value; 3], quorum: usize) -> Self {
            Self {
                answers,
                quorum,
                asked: Mutex::new(0),
                arrived: Condvar::new(),
            }
        }

        fn gather(&self) -> Result<()> {
            let mut asked = self
                .asked
                .lock()
                .expect("the head count must stay available");
            *asked += 1;
            self.arrived.notify_all();
            let clock = self
                .arrived
                .wait_timeout_while(asked, Duration::from_secs(60), |asked| *asked < self.quorum)
                .expect("the head count must stay available")
                .1;
            if clock.timed_out() {
                bail!("a picture check waited for another one to answer");
            }
            Ok(())
        }
    }

    impl ModelProvider for Inspectors {
        fn generate(&self, request: ModelRequest) -> Result<ModelReply> {
            let ModelRequest::Text { stage, .. } = request else {
                bail!("a picture check asked for media");
            };
            let answer = match stage {
                GenerationStage::Recall => &self.answers[0],
                GenerationStage::Fidelity => &self.answers[1],
                GenerationStage::Zoom => &self.answers[2],
                other => bail!("a picture check asked for {other:?}"),
            };
            self.gather()?;
            Ok(ModelReply::new(
                ModelOutput::Text {
                    text: answer.to_string(),
                    truncated: false,
                },
                CostRecord::new("inspector", 1, 73, 19, 92, GenerationCost::from_nanos(391)),
            ))
        }
    }

    /// Takes a few bills and refuses all the others.
    struct ClosingBooks {
        room: Mutex<usize>,
    }

    impl GenerationCostLedger for ClosingBooks {
        fn record(&self, _scope: GenerationScope, _usage: &CostRecord) -> Result<()> {
            let mut room = self.room.lock().expect("the books must stay available");
            *room = room
                .checked_sub(1)
                .ok_or_else(|| anyhow::anyhow!("the books are closed"))?;
            Ok(())
        }
    }

    fn clean() -> [Value; 3] {
        [
            json!({
                "decision": "ALLOW",
                "evidence": [],
                "literal_writing_present": false,
                "literal_evidence": [],
                "reason": "No answer-bearing writing is visible"
            }),
            json!({
                "scene_fidelity_decision": "ALLOW",
                "scene_fidelity_evidence": [],
                "reason": "Every required subject and relation is visible"
            }),
            json!({
                "literal_writing_present": false,
                "literal_evidence": [],
                "reason": "No writing is visible at any scale"
            }),
        ]
    }

    fn leaking() -> Value {
        json!({
            "decision": "REJECT",
            "evidence": [{
                "reading": "misunderstanding",
                "location": "upper sign",
                "kind": "FOCUS"
            }],
            "literal_writing_present": true,
            "literal_evidence": [{
                "description": "the word misunderstanding",
                "location": "upper sign",
                "kind": "WRITING"
            }],
            "reason": "The hidden answer is visible"
        })
    }

    fn paced(answers: [Value; 3], pace: Pace, costs: CostRecorder) -> PacedRecall {
        let quorum = if pace == Pace::in_turn() { 1 } else { 3 };
        let client = GeminiClient::from_provider(
            Arc::new(Inspectors::new(answers, quorum)),
            GeminiProfile::external("inspectors-v1", Arc::new(EmbeddedPrompts)),
            Look::default(),
        );
        PacedRecall::new(GeminiRecall::new(client, recall_card(), costs), pace)
    }

    #[test]
    fn three_checks_at_once_cannot_change_the_verdict_of_a_picture() {
        let [recall, fidelity, zoom] = clean();
        let changed = json!({
            "scene_fidelity_decision": "ALLOW",
            "scene_fidelity_evidence": [{
                "requirement": "two confused people facing one another",
                "observed": "one person alone",
                "location": "p1",
                "kind": "MISSING_REQUIRED_SUBJECT"
            }],
            "reason": "One of the two people is missing"
        });
        let scribbled = json!({
            "literal_writing_present": true,
            "literal_evidence": [{
                "description": "four rows of pseudo-writing on a distant board",
                "location": "crop 8 lower-center; original lower-center",
                "kind": "PSEUDO_WRITING"
            }],
            "reason": "The enlarged board contains writing-like rows"
        });
        let garbled = json!("no verdict");
        let told = |pace| {
            [
                clean(),
                [leaking(), fidelity.clone(), zoom.clone()],
                [leaking(), garbled.clone(), garbled.clone()],
                [recall.clone(), changed.clone(), scribbled.clone()],
                [garbled.clone(), fidelity.clone(), zoom.clone()],
                [recall.clone(), garbled.clone(), scribbled.clone()],
                [recall.clone(), changed.clone(), garbled.clone()],
            ]
            .map(|answers| {
                let directory = tempdir().expect("a paced review cache must be created");
                let costs = CostRecorder::new(
                    Cache::new("paced-review", directory.path()),
                    Artifact::Picture,
                );
                paced(answers, pace, costs)
                    .review(&recall_scene(), source_png().as_slice())
                    .map_err(|error| format!("{error:#}"))
            })
        };
        assert_eq!(
            told(Pace::in_turn().with_concurrent_checks()),
            told(Pace::in_turn()),
            "checks asked at once waited for each other or judged a picture differently"
        );
    }

    #[test]
    fn a_picture_turned_away_at_once_cannot_hide_the_price_of_its_other_checks() {
        let directory = tempdir().expect("a rejected review cache must be created");
        let cache = Cache::new("rejected-review", directory.path());
        let [_, fidelity, zoom] = clean();
        let review = paced(
            [leaking(), fidelity, zoom],
            Pace::in_turn().with_concurrent_checks(),
            CostRecorder::new(cache.clone(), Artifact::Picture),
        )
        .review(&recall_scene(), source_png().as_slice())
        .expect("a leaking picture must still get its verdict");
        let cost = load_cost_record(&cache, Artifact::Picture)
            .expect("the price of the checks must load")
            .expect("the price of the checks must be recorded");
        assert_eq!(
            (review.allows(), cost.requests(), cost.cost().nanos()),
            (false, 3, 3 * 391),
            "checks bought for a picture that was turned away are missing from its price"
        );
    }

    #[test]
    fn a_bill_nobody_recorded_cannot_hide_behind_a_verdict() {
        let [_, fidelity, zoom] = clean();
        let rejected = [leaking(), fidelity, zoom];
        let hidden = (0..3)
            .flat_map(|room| [(room, clean()), (room, rejected.clone())])
            .filter(|(room, answers)| {
                let directory = tempdir().expect("an unbilled review cache must be created");
                let costs = CostRecorder::attributed(
                    Cache::new("unbilled-review", directory.path()),
                    Artifact::Picture,
                    Some(SlotCostAttribution::new(
                        Arc::new(ClosingBooks {
                            room: Mutex::new(*room),
                        }),
                        Some(0),
                    )),
                );
                let pace = Pace::in_turn().with_concurrent_checks();
                paced(answers.clone(), pace, costs)
                    .review(&recall_scene(), source_png().as_slice())
                    .err()
                    .is_none_or(|error| !error.is::<StateFailure>())
            })
            .count();
        assert_eq!(
            hidden, 0,
            "a picture was judged although the price of one of its checks was not recorded"
        );
    }

    #[test]
    fn language_profiles_compose_direct_llm_or_exact_ocr_text_gates() {
        let directory = tempdir().expect("text-gate composition cache must be created");
        let cache = Cache::new("text-gate", directory.path());
        let costs = CostRecorder::new(cache, Artifact::Picture);
        let client = GeminiClient::new("test-key", HttpTransport::new());
        let routes = ["he", "vi", "ko", "ar", "hi", "th", "uk"].map(|code| {
            let language = catalog()
                .item(code)
                .expect("supported language must have one profile");
            let gate = GeminiTextGate::new(
                &language,
                directory.path().to_path_buf(),
                client.clone(),
                costs.clone(),
                crate::generation::manga::NativeOutput::Suppress,
            );
            (gate.gate(), gate.ocr_model())
        });
        assert_eq!(
            routes,
            [
                (TextReviewGate::LlmJudge, None),
                (TextReviewGate::LlmJudge, None),
                (TextReviewGate::Ocr, Some(OcrModel::Korean)),
                (TextReviewGate::Ocr, Some(OcrModel::Arabic)),
                (TextReviewGate::Ocr, Some(OcrModel::Devanagari)),
                (TextReviewGate::Ocr, Some(OcrModel::Th)),
                (TextReviewGate::Ocr, Some(OcrModel::Cyrillic)),
            ],
            "language profiles constructed an OCR detector for HE/VI or selected a wrong OCR bundle"
        );
    }

    #[test]
    fn scale_aware_recall_merges_one_zoom_request_after_a_clean_full_review() {
        let transport = ScriptedTransport::new(vec![
            json!({
                "decision": "ALLOW",
                "evidence": [],
                "literal_writing_present": false,
                "literal_evidence": [],
                "reason": "No answer-bearing writing is visible"
            }),
            json!({
                "scene_fidelity_decision": "ALLOW",
                "scene_fidelity_evidence": [],
                "reason": "Every required subject and relation is visible"
            }),
            json!({
                "literal_writing_present": false,
                "literal_evidence": [{
                    "description": "four organized pseudo-writing rows on a distant board",
                    "location": "crop 8 lower-center; original lower-center",
                    "kind": "PSEUDO_WRITING"
                }],
                "reason": "The enlarged board contains writing-like rows"
            }),
        ]);
        let requests = transport.requests.clone();
        let directory = tempdir().expect("scale-aware recall cache must be created");
        let cache = Cache::new("scale-aware-recall", directory.path());
        let costs = CostRecorder::new(cache.clone(), Artifact::Picture);
        let recall = GeminiRecall::new(GeminiClient::new("key", transport), recall_card(), costs);
        let review = recall
            .review(&recall_scene(), source_png().as_slice())
            .expect("scale-aware recall must return a merged verdict");
        let archived = serde_json::to_value(&review).expect("merged recall must serialize");
        let cost = load_cost_record(&cache, Artifact::Picture)
            .expect("scale-aware recall cost must load")
            .expect("scale-aware recall cost must exist");
        let sent = requests.borrow();
        assert_eq!(
            (
                sent.len(),
                sent[1]["contents"][0]["parts"].as_array().map(Vec::len),
                sent[2]["contents"][0]["parts"].as_array().map(Vec::len),
                review.allows(),
                review.literal_rejection().is_some(),
                archived["fidelity_inspected"].as_bool(),
                archived["zoom_inspected"].as_bool(),
                cost.model(),
                cost.requests(),
            ),
            (
                3,
                Some(2),
                Some(10),
                true,
                true,
                Some(true),
                Some(true),
                "gemini-helium",
                3,
            ),
            "clean full recall did not run dedicated fidelity before exactly one zoom scan"
        );
    }

    #[test]
    fn dedicated_fidelity_rejection_still_completes_zoom_and_preserves_semantic_allow() {
        let transport = ScriptedTransport::new(vec![
            json!({
                "decision": "ALLOW",
                "evidence": [],
                "literal_writing_present": false,
                "literal_evidence": [],
                "reason": "No answer-bearing writing is visible"
            }),
            json!({
                "scene_fidelity_decision": "ALLOW",
                "scene_fidelity_evidence": [{
                    "requirement": "touchy_man must remain the same person in p1 and p2",
                    "observed": "p1 shows an older heavy square-faced man while p2 shows a younger slim soft-faced man",
                    "location": "touchy_man in left p1 and listener in right p2",
                    "kind": "BROKEN_SUBJECT_CONTINUITY"
                }],
                "reason": "The repeated subject is substituted"
            }),
            json!({
                "literal_writing_present": false,
                "literal_evidence": [],
                "reason": "No writing is visible at any scale"
            }),
        ]);
        let requests = transport.requests.clone();
        let directory = tempdir().expect("dedicated fidelity cache must be created");
        let cache = Cache::new("dedicated-fidelity-recall", directory.path());
        let costs = CostRecorder::new(cache.clone(), Artifact::Picture);
        let recall = GeminiRecall::new(GeminiClient::new("key", transport), recall_card(), costs);
        let review = recall
            .review(&recall_scene(), source_png().as_slice())
            .expect("dedicated fidelity rejection must return a merged verdict");
        let archived = serde_json::to_value(&review).expect("fidelity review must serialize");
        let cost = load_cost_record(&cache, Artifact::Picture)
            .expect("dedicated fidelity cost must load")
            .expect("dedicated fidelity cost must exist");
        assert_eq!(
            (
                requests.borrow().len(),
                review.allows(),
                review.scene_fidelity_rejection().is_some(),
                review.literal_rejection(),
                archived["scene_fidelity_decision"].as_str(),
                archived["scene_fidelity_evidence"][0]["kind"].as_str(),
                archived["fidelity_inspected"].as_bool(),
                archived["zoom_inspected"].as_bool(),
                cost.model(),
                cost.requests(),
            ),
            (
                3,
                true,
                true,
                None,
                Some("REJECT"),
                Some("BROKEN_SUBJECT_CONTINUITY"),
                Some(true),
                Some(true),
                "gemini-helium",
                3,
            ),
            "a score-only fidelity finding stopped the inspection chain before zoom"
        );
    }

    #[test]
    fn scale_aware_recall_skips_zoom_only_after_answer_leakage() {
        let transport = ScriptedTransport::new(vec![json!({
            "decision": "REJECT",
            "evidence": [{
                "reading": "misunderstanding",
                "location": "upper sign",
                "kind": "FOCUS"
            }],
            "literal_writing_present": true,
            "literal_evidence": [{
                "description": "the word misunderstanding",
                "location": "upper sign",
                "kind": "WRITING"
            }],
            "reason": "The hidden answer is visible"
        })]);
        let requests = transport.requests.clone();
        let directory = tempdir().expect("skip-path recall cache must be created");
        let costs = CostRecorder::new(
            Cache::new("skip-scale-aware-recall", directory.path()),
            Artifact::Picture,
        );
        let recall = GeminiRecall::new(GeminiClient::new("key", transport), recall_card(), costs);
        let review = recall
            .review(&recall_scene(), source_png().as_slice())
            .expect("a leaking full review must return without further requests");
        assert_eq!(
            (
                requests.borrow().len(),
                serde_json::to_value(review).expect("leaking review must serialize")
                    ["zoom_inspected"]
                    .as_bool(),
            ),
            (1, Some(false)),
            "the inspection chain kept spending requests after answer leakage"
        );
    }

    #[test]
    fn cosmetic_full_review_findings_still_complete_the_inspection_chain() {
        let transport = ScriptedTransport::new(vec![
            json!({
                "decision": "ALLOW",
                "evidence": [],
                "literal_writing_present": false,
                "literal_evidence": [{
                    "description": "organized pseudo-writing rows",
                    "location": "lower board",
                    "kind": "PSEUDO_WRITING"
                }],
                "reason": "No answer-bearing writing is visible"
            }),
            json!({
                "scene_fidelity_decision": "ALLOW",
                "scene_fidelity_evidence": [],
                "reason": "Every required subject and relation is visible"
            }),
            json!({
                "literal_writing_present": false,
                "literal_evidence": [],
                "reason": "No writing is visible at any scale"
            }),
        ]);
        let requests = transport.requests.clone();
        let directory = tempdir().expect("cosmetic-chain recall cache must be created");
        let costs = CostRecorder::new(
            Cache::new("cosmetic-chain-recall", directory.path()),
            Artifact::Picture,
        );
        let recall = GeminiRecall::new(GeminiClient::new("key", transport), recall_card(), costs);
        let review = recall
            .review(&recall_scene(), source_png().as_slice())
            .expect("a cosmetic finding must not abort the inspection chain");
        assert_eq!(
            (
                requests.borrow().len(),
                serde_json::to_value(review).expect("cosmetic review must serialize")
                    ["zoom_inspected"]
                    .as_bool(),
            ),
            (3, Some(true)),
            "a cosmetic full-review finding stopped the inspection chain before zoom"
        );
    }
}
