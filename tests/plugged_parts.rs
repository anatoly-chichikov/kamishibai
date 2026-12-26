//! A stranger's parts: their own model, picture style, gentle world, scene author, and page rule,
//! plugged without touching the core.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use kamishibai::application::{GenerationRun, LearningTarget, Understanding};
use kamishibai::generation::VisualResult;
use kamishibai::models::{
    DrawnPage, GenerationStage, Look, ModelOutput, ModelProvider, ModelReply, ModelRequest,
    PageFault, PageRule, Parts, PictureStyle, Resend, SceneAuthor, SceneDesk, SceneDraft,
    SceneQuestion, SoftWorld,
};
use kamishibai::session::{CardDraft, CostRecord, RawInputBatch};
use serde_json::Value;
use tempfile::TempDir;

struct Watercolor;

impl PictureStyle for Watercolor {
    fn name(&self) -> &str {
        "watercolor-v1"
    }

    fn prompt(&self, scene: &Value) -> Result<String> {
        let panels = scene
            .pointer("/manga_panel/panels")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        Ok(format!("WATERCOLOR wash of {panels} framed scenes"))
    }
}

struct Cranes {
    admitted: Mutex<Vec<String>>,
}

impl Cranes {
    fn new() -> Self {
        Self {
            admitted: Mutex::new(Vec::new()),
        }
    }
}

impl SoftWorld for Cranes {
    fn name(&self) -> &str {
        "cranes-v1"
    }

    fn brief(&self) -> &str {
        "SOFT WORLD\nOnly folded paper cranes act here."
    }

    fn admit(&self, _scene: &Value, prompt: &str) -> Result<()> {
        self.admitted
            .lock()
            .expect("admission log must remain available")
            .push(String::from(prompt));
        Ok(())
    }
}

struct Storyteller;

impl SceneAuthor for Storyteller {
    fn name(&self) -> &str {
        "storyteller-v1"
    }

    fn write(
        &self,
        language: &str,
        term: &str,
        sentence: &str,
        _attempt: u8,
        desk: &mut dyn SceneDesk,
    ) -> VisualResult<SceneDraft> {
        let story = desk.ask(SceneQuestion::new(
            format!("STORYTELLER {language} {term}: {sentence}"),
            serde_json::json!({"type": "object"}),
        ))?;
        Ok(SceneDraft::new(serde_json::from_str(&story)?))
    }
}

/// Finds the same fault with every page, however it is drawn.
struct Grumbler;

impl PageRule for Grumbler {
    fn name(&self) -> &str {
        "grumbler-v1"
    }

    fn fault(&self, scene: &Value, page: &DrawnPage<'_>) -> Option<PageFault> {
        let (width, height, _) = page.into_parts();
        let event = &scene["manga_panel"]["semantic_spine"]["literal_event"];
        Some(PageFault::new(
            24,
            format!("{width}x{height} is no size for {event}"),
        ))
    }
}

struct Studio {
    refusals: Mutex<u8>,
    seen: Mutex<Vec<(GenerationStage, String)>>,
}

impl Studio {
    fn refusing(pictures: u8) -> Self {
        Self {
            refusals: Mutex::new(pictures),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn prompts(&self, stage: GenerationStage) -> Vec<String> {
        self.seen
            .lock()
            .expect("request log must remain available")
            .iter()
            .filter(|(seen, _)| *seen == stage)
            .map(|(_, prompt)| prompt.clone())
            .collect()
    }
}

impl ModelProvider for Studio {
    fn generate(&self, request: ModelRequest) -> Result<ModelReply> {
        let (stage, prompt, output) = match request {
            ModelRequest::Text { stage, prompt, .. } => {
                let value = match stage {
                    GenerationStage::Intake => {
                        serde_json::json!({"target_lang":"VI","items":[{"term":"mèo","senses":[{"understanding":"a cat"}],"selected":0,"ok":true}]})
                    }
                    GenerationStage::Metadata => serde_json::json!({
                        "pronunciation":"mɛw", "transcription":"kɔn mɛw ŋu",
                        "meaning":"a cat", "importance":5,
                        "source_sentence":"The cat sleeps on the windowsill", "source_highlight":"cat",
                        "source_hint":"A furry household animal", "source_context":"A concrete animal noun",
                        "target_sentence":"Con mèo ngủ trên bậu cửa sổ",
                        "labels":{"register":"neutral","level":"a1","type":"statement","approx":[]}
                    }),
                    GenerationStage::Phonetics => {
                        serde_json::json!({"pronunciation":"mɛw", "transcription":"kɔn mɛw ŋu"})
                    }
                    GenerationStage::Explanation => super::explanation::cat_response(),
                    GenerationStage::Features => super::gemini::scene_features(),
                    GenerationStage::Scene if prompt.starts_with("STORYTELLER") => {
                        serde_json::json!({
                            "semantic_spine": {"literal_event": "A cat dreams on the windowsill"},
                            "panels": [{
                                "semantic_job": "the sleeping cat",
                                "scene": {
                                    "description": "The cat sleeps curled on the sill in soft morning light.",
                                    "subjects": [{"id": "cat", "figure": "a small tabby cat"}]
                                }
                            }]
                        })
                    }
                    GenerationStage::Scene => super::gemini::dynamic_scene(),
                    GenerationStage::Text => {
                        serde_json::json!({"decision":"ALLOW","evidence":[],"reason":"No writing is visible"})
                    }
                    GenerationStage::Recall => {
                        serde_json::json!({"decision":"ALLOW","evidence":[],"literal_writing_present":false,"literal_evidence":[],"page_frame":"FRAMED","reason":"No answer-bearing writing is visible"})
                    }
                    GenerationStage::Fidelity => {
                        serde_json::json!({"scene_fidelity_decision":"ALLOW","scene_fidelity_evidence":[],"reason":"The scene remains visible"})
                    }
                    GenerationStage::Zoom => {
                        serde_json::json!({"literal_writing_present":false,"literal_evidence":[],"reason":"No writing is visible at any scale"})
                    }
                    other => anyhow::bail!("unexpected text stage {other:?}"),
                };
                (
                    stage,
                    prompt,
                    ModelOutput::Text {
                        text: value.to_string(),
                        truncated: false,
                    },
                )
            }
            ModelRequest::Image { prompt, .. } => {
                let mut refusals = self
                    .refusals
                    .lock()
                    .expect("refusal counter must remain available");
                let output = if *refusals > 0 {
                    *refusals -= 1;
                    ModelOutput::Refused
                } else {
                    ModelOutput::Image(framed()?)
                };
                (GenerationStage::Picture, prompt, output)
            }
            ModelRequest::Speech { prompt, .. } => (
                GenerationStage::Speech,
                prompt,
                ModelOutput::Speech(vec![17, 0, 31, 0, 29, 0, 0, 0]),
            ),
        };
        self.seen
            .lock()
            .expect("request log must remain available")
            .push((stage, prompt));
        Ok(ModelReply::new(
            output,
            CostRecord::unreported(format!("studio/{stage:?}")),
        ))
    }
}

/// Give the ready answer to any request of a workflow.
pub(super) fn answer(request: ModelRequest) -> Result<ModelOutput> {
    let (output, _) = Studio::refusing(0).generate(request)?.into_parts();
    Ok(output)
}

/// Plug a stranger's style and gentle world at once.
pub(super) fn look() -> Look {
    Look::new(
        Arc::new(Watercolor),
        Some(Arc::new(Cranes::new())),
        Resend::Automatic,
    )
}

fn framed() -> Result<Vec<u8>> {
    let mut image = image::GrayImage::from_pixel(1024, 1024, image::Luma([255]));
    for y in 20..1004 {
        for x in 20..1004 {
            if !(28..996).contains(&x)
                || !(28..996).contains(&y)
                || ((390..620).contains(&x) && (440..615).contains(&y))
            {
                image.put_pixel(x, y, image::Luma([0]));
            }
        }
    }
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(image).write_to(&mut bytes, image::ImageFormat::Png)?;
    Ok(bytes.into_inner())
}

fn produced(studio: Arc<Studio>, look: Look, directory: &TempDir) -> Vec<CardDraft> {
    let workflow = kamishibai::models::workflow(
        studio,
        Parts::new(look, Arc::new(kamishibai::gemini::EmbeddedPrompts)),
        "studio-v1",
        directory.path().join("cache"),
        directory.path().join("output"),
        None,
    )
    .expect("a stranger's parts must compose");
    let target = LearningTarget::Explicit(
        kamishibai::languages::catalog()
            .resolve("VI")
            .expect("Vietnamese must resolve"),
    );
    let understood = workflow
        .understand(&RawInputBatch::new("mèo"), "EN", &target)
        .expect("understanding must decode");
    let drafts = kamishibai::application::drafts_for(
        understood.candidates(),
        &kamishibai::session::LanguagePair::new("VI", "EN"),
    );
    let mut run = GenerationRun::new(drafts).expect("the run must start");
    while run
        .advance(&workflow)
        .expect("each artifact must settle")
        .is_some()
    {}
    run.into_drafts()
}

fn soft_files(directory: &TempDir) -> usize {
    fn count(path: &std::path::Path) -> usize {
        std::fs::read_dir(path).map_or(0, |entries| {
            entries
                .filter_map(std::result::Result::ok)
                .map(|entry| {
                    let path = entry.path();
                    if path.is_dir() {
                        count(&path)
                    } else {
                        usize::from(
                            path.file_name().and_then(|name| name.to_str())
                                == Some(kamishibai::generation::artifact_cache::SOFT_FILE),
                        )
                    }
                })
                .sum()
        })
    }
    count(directory.path())
}

#[test]
fn a_plugged_style_cannot_be_replaced_by_the_built_in_one() {
    let directory = TempDir::new().expect("temporary job root must exist");
    let studio = Arc::new(Studio::refusing(0));
    let drafts = produced(
        studio.clone(),
        Look::new(Arc::new(Watercolor), None, Resend::Automatic),
        &directory,
    );
    assert_eq!(
        (
            drafts.iter().all(|draft| draft.artifacts().all_ready()),
            studio.prompts(GenerationStage::Picture),
        ),
        (
            true,
            vec![String::from("WATERCOLOR wash of 1 framed scenes")]
        ),
        "the drawing model was asked in a style the application did not plug"
    );
}

#[test]
fn a_refused_picture_cannot_skip_the_plugged_gentle_world() {
    let directory = TempDir::new().expect("temporary job root must exist");
    let studio = Arc::new(Studio::refusing(1));
    let cranes = Arc::new(Cranes::new());
    let drafts = produced(
        studio.clone(),
        Look::new(
            Arc::new(Watercolor),
            Some(cranes.clone()),
            Resend::Automatic,
        ),
        &directory,
    );
    let retold = |stage| {
        studio
            .prompts(stage)
            .iter()
            .filter(|prompt| prompt.ends_with("\n\nSOFT WORLD\nOnly folded paper cranes act here."))
            .count()
    };
    let admitted = cranes
        .admitted
        .lock()
        .expect("admission log must remain available")
        .clone();
    assert_eq!(
        (
            drafts.iter().all(|draft| draft.artifacts().all_ready()),
            studio.prompts(GenerationStage::Picture).len(),
            retold(GenerationStage::Features),
            retold(GenerationStage::Scene),
            admitted
                .iter()
                .all(|prompt| prompt.starts_with("WATERCOLOR")),
            admitted.is_empty(),
        ),
        (true, 2, 1, 1, true, false),
        "a refused picture was not retold once in the plugged world and checked by it"
    );
}

#[test]
fn an_empty_world_socket_cannot_invent_a_gentle_retelling() {
    let directory = TempDir::new().expect("temporary job root must exist");
    let studio = Arc::new(Studio::refusing(1));
    let drafts = produced(
        studio.clone(),
        Look::new(Arc::new(Watercolor), None, Resend::Automatic),
        &directory,
    );
    let worded = [GenerationStage::Features, GenerationStage::Scene]
        .into_iter()
        .flat_map(|stage| studio.prompts(stage))
        .filter(|prompt| prompt.contains("SOFT WORLD"))
        .count();
    assert_eq!(
        (
            drafts.iter().all(|draft| draft.artifacts().all_ready()),
            studio.prompts(GenerationStage::Picture).len(),
            worded,
            soft_files(&directory),
        ),
        (true, 2, 0, 0),
        "a refusal without a plugged world asked for a retelling or left gentle state behind"
    );
}

#[test]
fn a_plugged_author_cannot_share_the_scene_with_the_built_in_requests() {
    let directory = TempDir::new().expect("temporary job root must exist");
    let studio = Arc::new(Studio::refusing(0));
    let drafts = produced(
        studio.clone(),
        Look::new(Arc::new(Watercolor), None, Resend::Automatic).with_author(Arc::new(Storyteller)),
        &directory,
    );
    let events = drafts
        .iter()
        .filter_map(|draft| draft.artifacts().scene().file())
        .map(|file| {
            let scene = std::fs::read(file.path()).expect("a finished scene must stay readable");
            serde_json::from_slice::<Value>(&scene).expect("a finished scene must decode")
                ["manga_panel"]["semantic_spine"]
                .clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        (
            drafts.iter().all(|draft| draft.artifacts().all_ready()),
            studio.prompts(GenerationStage::Features),
            studio.prompts(GenerationStage::Scene),
            events,
        ),
        (
            true,
            Vec::<String>::new(),
            vec![String::from(
                "STORYTELLER Vietnamese mèo: Con mèo ngủ trên bậu cửa sổ"
            )],
            vec![serde_json::json!({"literal_event": "A cat dreams on the windowsill"})],
        ),
        "the core asked for a scene past the plugged author or changed what the author said"
    );
}

#[test]
fn a_refused_picture_cannot_be_retold_past_the_plugged_author() {
    let directory = TempDir::new().expect("temporary job root must exist");
    let studio = Arc::new(Studio::refusing(1));
    let cranes = Arc::new(Cranes::new());
    let drafts = produced(
        studio.clone(),
        Look::new(
            Arc::new(Watercolor),
            Some(cranes.clone()),
            Resend::Automatic,
        )
        .with_author(Arc::new(Storyteller)),
        &directory,
    );
    let told = "STORYTELLER Vietnamese mèo: Con mèo ngủ trên bậu cửa sổ";
    let unasked = cranes
        .admitted
        .lock()
        .expect("admission log must remain available")
        .is_empty();
    assert_eq!(
        (
            drafts.iter().all(|draft| draft.artifacts().all_ready()),
            studio.prompts(GenerationStage::Features),
            studio.prompts(GenerationStage::Scene),
            unasked,
        ),
        (
            true,
            Vec::<String>::new(),
            vec![
                String::from(told),
                format!("{told}\n\nSOFT WORLD\nOnly folded paper cranes act here."),
            ],
            false,
        ),
        "a refused picture was retold without the plugged author or without the gentle world"
    );
}

#[test]
fn a_page_the_plugged_rule_refuses_cannot_leave_the_card_without_a_picture() {
    let directory = TempDir::new().expect("temporary job root must exist");
    let studio = Arc::new(Studio::refusing(0));
    let drafts = produced(
        studio.clone(),
        Look::new(Arc::new(Watercolor), None, Resend::Automatic).with_page_rule(Arc::new(Grumbler)),
        &directory,
    );
    let faults = drafts
        .iter()
        .flat_map(|draft| draft.artifacts().picture().faults())
        .map(|fault| {
            (
                String::from(fault.category()),
                fault
                    .reason()
                    .contains("1024x1024 is no size for \"A cat sleeps on the windowsill\""),
                fault.scorecard().is_some(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        (
            drafts.iter().all(|draft| draft.artifacts().all_ready()),
            studio.prompts(GenerationStage::Picture).len(),
            studio.prompts(GenerationStage::Recall).len(),
            faults,
        ),
        (true, 4, 4, vec![(String::from("topology"), true, true); 3],),
        "a refused page went unjudged, unexplained, or cost the card its picture"
    );
}
