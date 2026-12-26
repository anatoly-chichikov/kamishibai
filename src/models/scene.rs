//! The scene socket: an author says what is drawn, and the core turns it into a checked scene.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde_json::Value;

use super::GenerationStage;
use crate::generation::VisualResult;
use crate::generation::lettering::plain;

/// Writes the scene of one card.
///
/// Implement this to plug another scene author without editing the core;
/// [`MangaStoryboard`](super::MangaStoryboard) is the built-in one. The core chooses the
/// layout, checks the finished scene, and judges the returned picture. Callers include this
/// author's revision in their cache identity.
/// Experimental embedding API; compatibility is not guaranteed.
pub trait SceneAuthor: Send + Sync {
    /// Name this author and its revision.
    fn name(&self) -> &str;

    /// Write a scene for the studied term in its sentence, asking the model through the desk.
    ///
    /// Attempts count from zero. Hand the desk's failures on unchanged: they carry the
    /// refusals and pauses the core acts on.
    /// Experimental embedding API; compatibility is not guaranteed.
    fn write(
        &self,
        language: &str,
        term: &str,
        sentence: &str,
        attempt: u8,
        desk: &mut dyn SceneDesk,
    ) -> VisualResult<SceneDraft>;
}

/// The only way from a scene author to the model.
///
/// The core records the price of every answer here, adds the brief of a gentle retelling to
/// every question, and archives the last answer when no scene comes out of it.
/// Experimental embedding API; compatibility is not guaranteed.
pub trait SceneDesk {
    /// Send one question and return the answer without its Markdown fences.
    fn ask(&mut self, question: SceneQuestion) -> VisualResult<String>;
}

/// One question of a scene author, with the JSON Schema its answer follows.
///
/// An application's own provider always receives the schema. The built-in Gemini client sends
/// it when Gemini supports every keyword in it, and asks for plain JSON otherwise or once
/// Gemini has refused it. So an author checks what it reads.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneQuestion {
    stage: GenerationStage,
    prompt: String,
    schema: Value,
}

impl SceneQuestion {
    /// Ask for the scene itself.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn new(prompt: impl Into<String>, schema: Value) -> Self {
        Self {
            stage: GenerationStage::Scene,
            prompt: prompt.into(),
            schema,
        }
    }

    /// Ask for the page plan that precedes the scene, at the stage of layout features.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn planning(self) -> Self {
        Self {
            stage: GenerationStage::Features,
            ..self
        }
    }

    /// Consume the question into its stage, its prompt, and its schema.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn into_parts(self) -> (GenerationStage, String, Value) {
        (self.stage, self.prompt, self.schema)
    }
}

/// A scene as its author wrote it, before the core lays it out and checks it.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneDraft {
    scene: Value,
    plan: Option<Value>,
}

impl SceneDraft {
    /// Hand over a scene: the JSON a [`PictureStyle`](super::PictureStyle) reads, without its layout.
    ///
    /// These words have to be there:
    ///
    /// ```json
    /// {
    ///   "semantic_spine": {"literal_event": "A night crew brings the ferry in."},
    ///   "panels": [
    ///     {
    ///       "semantic_job": "the lantern on the deck",
    ///       "narrative_weight": "primary",
    ///       "scene": {
    ///         "description": "A lantern swings over the wet deck; the skipper looks up at it.",
    ///         "subjects": [{"id": "skipper", "figure": "a stout old man in oilskins"}]
    ///       }
    ///     }
    ///   ]
    /// }
    /// ```
    ///
    /// The panels are the one to four views of the page in reading order, and `semantic_job`
    /// is the one thing a view is there to show. When there are several, exactly one of them
    /// is `primary`.
    ///
    /// Everything else the built-in author says is optional: the camera, the place, a pose,
    /// the light, a metaphor. `assets/layout_scene_schema.json` lists it all. What an author
    /// leaves unsaid stays unsaid, and the paid checks do not ask about it; only an unsaid camera
    /// becomes the plainest one. Words the core does not know may stand in `semantic_spine`, in
    /// `page_design`, and anywhere in a panel; they reach the picture style as they are.
    ///
    /// Some names belong to the core, which replaces whatever stands there: `id`, `bounds`,
    /// `bleed`, `frame`, and `shot_contract` on a panel; `text_in_frame` in its `scene`;
    /// `axis_relation_from_previous`, `screen_direction`, `eyeline`, `match_on_action`, and
    /// `breakout` in its `continuity`; `layout`, `archetype`, `reading_path`, `dominant_panel`,
    /// `camera_arc`, `layout_rendering_directive`, and `special_device_budget` in `page_design`.
    /// A `special_device` there stays on the first attempt alone, when the layout allows it.
    ///
    /// On every attempt but the last a text that asks the artist for writing refuses the scene.
    /// The core looks for one in `semantic_spine`, in the `semantic_job` and the `scene` of every
    /// view, in the movement its `continuity` names, and in the texts of its shot in the plan. It
    /// does not look in `page_design` or in an unknown word that stands right on a panel.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn new(scene: Value) -> Self {
        Self { scene, plan: None }
    }

    /// Hand over the page plan this scene was written for.
    ///
    /// The plan follows the form `assets/layout_features_prompt.txt` asks for, and the camera of
    /// every view is taken from it. Without one the core reads a calm page off the scene: the
    /// views show one moment side by side, each by its own camera. On the first attempt the main
    /// one gets the largest panel when it is the first or the last; a later attempt may make the
    /// panels equal. Plan the page yourself when movement or a look joins its panels.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn with_plan(self, plan: Value) -> Self {
        Self {
            plan: Some(plan),
            ..self
        }
    }

    /// Put a plain word in place of every one an artist would draw as letters or plans.
    ///
    /// Such as `formula`, `chart`, or `caption`, in the texts and the ids of the scene. Two people
    /// whose ids become the same are refused by both names, because the artist would draw one
    /// person instead.
    /// Experimental embedding API; compatibility is not guaranteed.
    pub fn in_plain_words(self) -> Result<Self> {
        distinct(&self.scene)?;
        Ok(Self {
            scene: plainly(self.scene),
            ..self
        })
    }

    /// Consume the draft into its scene and the page plan it was written for.
    #[must_use]
    pub(crate) fn into_parts(self) -> (Value, Option<Value>) {
        (self.scene, self.plan)
    }
}

/// Refuse a scene in which two people would get the same plain id.
fn distinct(scene: &Value) -> Result<()> {
    let mut people = BTreeMap::new();
    for id in scene["panels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|panel| panel["scene"]["subjects"].as_array())
        .flatten()
        .filter_map(|person| person["id"].as_str())
        .map(str::trim)
    {
        let other = *people.entry(plain(id)).or_insert(id);
        ensure!(
            other == id,
            "people '{other}' and '{id}' of one scene share the plain id '{}'",
            plain(id)
        );
    }
    Ok(())
}

/// Rewrite every text of a JSON document and leave its keys, numbers, and order alone.
fn plainly(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(plain(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(plainly).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name, plainly(value)))
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use anyhow::bail;
    use serde_json::json;

    use super::*;
    use crate::gemini::{GeminiClient, Transport, TransportResponse};
    use crate::generation::{SceneMode, SceneSource};
    use crate::models::Look;

    /// Answers nothing, because a scene written in advance asks nothing.
    struct Silence;

    impl Transport for Silence {
        fn post(&self, _url: &str, _key: &str, _body: &str) -> Result<TransportResponse> {
            bail!("a scene written in advance asked the model")
        }
    }

    /// Hands over one scene written in advance, whatever the sentence is.
    struct Teller(SceneDraft);

    impl SceneAuthor for Teller {
        fn name(&self) -> &str {
            "teller-v1"
        }

        fn write(
            &self,
            _language: &str,
            _term: &str,
            _sentence: &str,
            _attempt: u8,
            _desk: &mut dyn SceneDesk,
        ) -> VisualResult<SceneDraft> {
            Ok(self.0.clone())
        }
    }

    /// Finish one draft the way a card does on this attempt.
    fn finished(draft: SceneDraft, attempt: u8) -> Result<Value> {
        let client = GeminiClient::new("offline", Silence)
            .with_look(Look::default().with_author(Arc::new(Teller(draft))));
        SceneSource::scene(
            &client,
            "Greek",
            "πορθμείο",
            "Το πορθμείο φεύγει την αυγή.",
            "el",
            attempt,
            SceneMode::Stock,
        )
        .map_err(crate::generation::VisualFailure::into_error)
    }

    /// Say only what a scene has to say, in this many views with this one as the main.
    fn ferry(views: usize, main: usize) -> Value {
        let crew = ["skipper", "deckhand", "passenger"];
        let panels = (0..views)
            .map(|view| {
                let subjects = crew[..view % 4]
                    .iter()
                    .map(|id| json!({"id": id, "figure": "a tall person in a dark wool coat"}))
                    .collect::<Vec<_>>();
                let mut panel = json!({
                    "semantic_job": "the lantern on the deck",
                    "scene": {
                        "description": "The lantern swings above the wet deck under heavy clouds.",
                        "subjects": subjects
                    }
                });
                if view == main {
                    panel["narrative_weight"] = json!("primary");
                }
                panel
            })
            .collect::<Vec<_>>();
        json!({
            "semantic_spine": {"literal_event": "The night crew brings the ferry in before the storm."},
            "panels": panels
        })
    }

    /// Take one word away from a scene, or put another one in its place.
    fn changed(mut scene: Value, pointer: &str, word: Option<Value>) -> Value {
        let (parent, name) = pointer
            .rsplit_once('/')
            .expect("a pointer must have a parent");
        let fields = scene
            .pointer_mut(parent)
            .and_then(Value::as_object_mut)
            .expect("the changed word must stand in an object");
        match word {
            Some(word) => fields.insert(String::from(name), word),
            None => fields.remove(name),
        };
        scene
    }

    #[test]
    fn a_scene_cannot_be_refused_for_what_its_author_left_unsaid() {
        let refused = (1..=4)
            .flat_map(|views| (0..views).map(move |main| (views, main)))
            .flat_map(|(views, main)| (0..4).map(move |attempt| (views, main, attempt)))
            .filter_map(|(views, main, attempt)| {
                finished(SceneDraft::new(ferry(views, main)), attempt)
                    .err()
                    .map(|error| (views, main, attempt, format!("{error:#}")))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refused,
            Vec::new(),
            "the core asked an author for more than a scene has to say"
        );
    }

    #[test]
    fn a_scene_cannot_pass_without_what_it_has_to_say() {
        let two = || ferry(2, 1);
        let subject = "/panels/1/scene/subjects/0";
        let broken = [
            changed(two(), "/semantic_spine", None),
            changed(two(), "/semantic_spine/literal_event", Some(json!(" "))),
            changed(two(), "/panels", Some(json!([]))),
            changed(two(), "/panels", ferry(5, 0).get("panels").cloned()),
            changed(two(), "/panels/0/semantic_job", None),
            changed(two(), "/panels/0/scene/description", Some(json!(""))),
            changed(two(), "/panels/0/scene/subjects", None),
            changed(two(), &format!("{subject}/id"), None),
            changed(two(), &format!("{subject}/figure"), Some(json!("  "))),
            changed(two(), "/panels/1/narrative_weight", None),
            changed(two(), "/panels/0/narrative_weight", Some(json!("primary"))),
        ];
        assert_eq!(
            broken.map(|scene| finished(SceneDraft::new(scene), 3).is_err()),
            [true; 11],
            "a scene without its event, a view, a person, or its main view was laid out"
        );
    }

    #[test]
    fn a_word_the_core_knows_cannot_be_said_wrong() {
        let wrong = [
            ("/panels/0/scene/camera", json!({"shot_scale": "gigantic"})),
            ("/panels/0/scene/camera", json!({"angle": "sideways"})),
            ("/panels/0/narrative_role", json!("hero")),
            ("/panels/1/scene/lighting", json!("")),
            ("/panels/1/scene/subjects/0/pose", json!(null)),
            ("/page_design", json!({"rhythm": "waltz"})),
        ];
        assert_eq!(
            wrong.map(|(pointer, word)| {
                finished(
                    SceneDraft::new(changed(ferry(2, 1), pointer, Some(word))),
                    3,
                )
                .is_err()
            }),
            [true; 6],
            "a word outside the vocabulary of the core was taken for one the author left out"
        );
    }

    #[test]
    fn a_word_the_core_does_not_know_cannot_be_lost_on_the_way_to_the_style() {
        let own = json!({"weather": ["gusty", 7], "seen": true});
        let places = [
            "/semantic_spine/tide",
            "/page_design/tide",
            "/panels/0/tide",
            "/panels/0/scene/tide",
        ];
        let scene = changed(ferry(1, 0), "/page_design", Some(json!({})));
        let scene = places.iter().fold(scene, |scene, place| {
            changed(scene, place, Some(own.clone()))
        });
        let scene = SceneDraft::new(scene)
            .in_plain_words()
            .and_then(|draft| finished(draft, 0))
            .expect("a scene with words of its author must be laid out");
        assert_eq!(
            places.map(|place| scene["manga_panel"].pointer(place).cloned()),
            [
                Some(own.clone()),
                Some(own.clone()),
                Some(own.clone()),
                Some(own)
            ],
            "a word of the author did not reach the picture style as it was"
        );
    }

    #[test]
    fn what_an_author_left_unsaid_cannot_be_filled_with_words() {
        let scene =
            finished(SceneDraft::new(ferry(2, 1)), 0).expect("a short scene must be laid out");
        let unsaid = [
            "/semantic_spine/memory_hook",
            "/page_design/eye_flow_summary",
            "/panels/1/narrative_role",
            "/panels/1/scene/subjects/0/pose",
            "/panels/1/scene/subjects/0/expression",
            "/panels/1/scene/subjects/0/blocking",
            "/panels/1/scene/environment",
            "/panels/1/scene/lighting",
            "/panels/1/scene/mood",
            "/panels/1/scene/camera/focus",
        ];
        assert_eq!(
            unsaid
                .into_iter()
                .filter(|place| scene["manga_panel"].pointer(place).is_some())
                .collect::<Vec<_>>(),
            Vec::<&str>::new(),
            "the core put its own words where the author had said nothing"
        );
    }

    #[test]
    fn a_text_on_a_sign_cannot_pass_before_the_last_attempt() {
        let sign = changed(
            ferry(1, 0),
            "/panels/0/scene/description",
            Some(json!("Text is visible on the sign above the pier.")),
        );
        assert_eq!(
            [0, 1, 2, 3].map(|attempt| finished(SceneDraft::new(sign.clone()), attempt).is_ok()),
            [false, false, false, true],
            "a request for writing got past the check early or cost the card its last scene"
        );
    }

    #[test]
    fn the_main_view_cannot_lose_the_largest_panel_on_the_first_attempt() {
        let largest = [(2, 0), (2, 1), (3, 0), (3, 2), (4, 0), (4, 3)].map(|(views, main)| {
            let scene = finished(SceneDraft::new(ferry(views, main)), 0)
                .expect("a short scene must be laid out");
            let area = |view: &usize| {
                let side = |name: &str| {
                    scene["manga_panel"]["panels"][view]["bounds"][name]
                        .as_i64()
                        .expect("a laid out panel must have its size")
                };
                side("width") * side("height")
            };
            (0..views).max_by_key(area)
        });
        assert_eq!(
            largest,
            [0, 1, 0, 2, 0, 3].map(Some),
            "the first page was built around another view than its author chose"
        );
    }

    #[test]
    fn two_people_cannot_become_one_in_plain_words() {
        let told = |ids: [&str; 2]| {
            let cast = |id: &str| json!([{"id": id, "figure": "a thin clerk in a grey coat"}]);
            let scene = changed(
                changed(ferry(2, 1), "/panels/0/scene/subjects", Some(cast(ids[0]))),
                "/panels/1/scene/subjects",
                Some(cast(ids[1])),
            );
            let refusal = SceneDraft::new(scene).in_plain_words().err()?;
            Some(ids.map(|id| refusal.to_string().contains(id)))
        };
        assert_eq!(
            [
                told(["chart_clerk", "chart_clerk"]),
                told(["chart_clerk", "graph_clerk"])
            ],
            [None, Some([true, true])],
            "two people got one plain id unnoticed, or one person in two views was refused"
        );
    }

    #[test]
    fn words_for_writing_cannot_stay_in_a_scene_told_in_plain_words() {
        let scene = json!({
            "semantic_spine": {"literal_event": "A clerk writes at dawn, without a caption."},
            "panels": [{
                "semantic_job": "a handwritten diagram",
                "scene": {
                    "description": "The chart_clerk bends over blueprints and NUMERALS.",
                    "subjects": [{"id": "chart_clerk", "figure": "a thin clerk with a label"}]
                }
            }]
        });
        let told = [
            Ok(SceneDraft::new(scene.clone())),
            SceneDraft::new(scene).in_plain_words(),
        ]
        .map(|draft| draft.and_then(|draft| finished(draft, 0)).is_ok());
        assert_eq!(
            told,
            [false, true],
            "a scene in plain words still asks for writing, or nobody checked the other one"
        );
    }
}
