//! The built-in scene author: one request plans the page, the next composes the scene for its layout.

use anyhow::{Context, Result};
use serde_json::Value;

use super::VisualResult;
use super::contracts::last_scene_attempt;
use super::layout::{LayoutRegistry, LayoutSelection, feature_prompt_data, render_feature_prompt};
use super::prompts::{layout_scene_prompt, layout_scene_schema};
use crate::gemini::decode_composer;
use crate::models::{SceneAuthor, SceneDesk, SceneDraft, SceneQuestion};

/// Words of the scene form the page plan settles, whatever the answer says or leaves out.
const SETTLED: [&str; 9] = [
    "special_device",
    "axis_relation_from_previous",
    "screen_direction",
    "shot_scale",
    "viewpoint",
    "viewpoint_subject_id",
    "framing",
    "angle",
    "depth_plan",
];

/// The built-in scene author, plugged by default beside [`MangaInk`](crate::models::MangaInk).
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Copy, Debug, Default)]
pub struct MangaStoryboard;

impl SceneAuthor for MangaStoryboard {
    fn name(&self) -> &str {
        "manga-storyboard"
    }

    fn write(
        &self,
        language: &str,
        term: &str,
        sentence: &str,
        attempt: u8,
        desk: &mut dyn SceneDesk,
    ) -> VisualResult<SceneDraft> {
        let registry = LayoutRegistry::embedded()?;
        let request = render_feature_prompt(&feature_prompt_data(language, term, sentence)?)?;
        let answer =
            desk.ask(SceneQuestion::new(request, registry.feature_schema()?).planning())?;
        let plan: Value = serde_json::from_str(&answer)
            .context("layout feature extractor returned invalid JSON")?;
        let features = registry.features(plan.clone(), last_scene_attempt(attempt))?;
        let layout = registry.choice(&features, term, attempt)?;
        let request = composition(language, term, sentence, &layout)?;
        let form = scene_schema()?;
        let answer = desk.ask(SceneQuestion::new(request, form.clone()))?;
        let scene = decode_composer(&answer)?;
        complete(&scene, &form, "scene")?;
        Ok(SceneDraft::new(scene).with_plan(plan))
    }
}

/// Refuse an answer without a word its form requires; a scene may be short, this author's may not.
fn complete(answer: &Value, form: &Value, place: &str) -> Result<()> {
    let required = form["required"].as_array().into_iter().flatten();
    for word in required.filter_map(Value::as_str) {
        if SETTLED.contains(&word) {
            continue;
        }
        let said = answer
            .get(word)
            .with_context(|| format!("the scene composer left '{word}' out of its {place}"))?;
        complete(said, &form["properties"][word], word)?;
    }
    for item in answer.as_array().into_iter().flatten() {
        complete(item, &form["items"], place)?;
    }
    Ok(())
}

/// Write the request for a scene inside its chosen layout.
fn composition(
    language: &str,
    term: &str,
    sentence: &str,
    layout: &LayoutSelection,
) -> Result<String> {
    Ok(layout_scene_prompt()
        .replace("{language}", language)
        .replace("{term}", term)
        .replace("{sentence}", sentence)
        .replace(
            "{layout_selection}",
            &serde_json::to_string_pretty(layout.json())?,
        )
        .replace(
            "{selected_layout}",
            &serde_json::to_string_pretty(&layout.composer_card()?)?,
        ))
}

/// Return the scene schema without the panel ceiling, which the chosen layout already sets.
fn scene_schema() -> Result<Value> {
    let mut schema: Value = serde_json::from_str(layout_scene_schema())?;
    schema
        .pointer_mut("/properties/panels")
        .and_then(Value::as_object_mut)
        .context("composer schema must contain panel constraints")?
        .remove("maxItems");
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers with prepared documents and remembers the questions.
    struct Prepared {
        answers: Vec<&'static str>,
        asked: Vec<SceneQuestion>,
    }

    impl SceneDesk for Prepared {
        fn ask(&mut self, question: SceneQuestion) -> VisualResult<String> {
            self.asked.push(question);
            Ok(String::from(self.answers.remove(0)))
        }
    }

    /// Fill the placeholders of one prompt file.
    fn filled(file: &str, values: &[(&str, &str)]) -> String {
        values
            .iter()
            .fold(String::from(file), |text, (name, value)| {
                text.replace(&format!("{{{name}}}"), value)
            })
    }

    #[test]
    fn the_built_in_author_cannot_ask_for_more_or_less_than_its_prompt_files() {
        let mut desk = Prepared {
            answers: vec![
                include_str!("../../tests/fixtures/composer-boundaries/revive-a0.features.json"),
                include_str!("../../tests/fixtures/composer-boundaries/revive-a0.expected.json"),
            ],
            asked: Vec::new(),
        };
        let sentence = "The paramedics managed to revive the drowning swimmer.";
        let draft = MangaStoryboard
            .write("English", "revive", sentence, 0, &mut desk)
            .expect("prepared documents must become a draft");
        let registry = LayoutRegistry::embedded().expect("the embedded registry must decode");
        let plan = draft
            .into_parts()
            .1
            .expect("the built-in author must hand over its page plan");
        let layout = registry
            .features(plan, false)
            .and_then(|features| registry.choice(&features, "revive", 0))
            .expect("a prepared plan must have a layout");
        let pretty = |value: &Value| {
            serde_json::to_string_pretty(value).expect("a layout document must be written")
        };
        let card = layout
            .composer_card()
            .expect("a chosen layout must describe itself");
        let facts = [
            ("language", "English"),
            ("term", "revive"),
            ("sentence", sentence),
            ("reading_direction", "left_to_right_top_to_bottom"),
        ];
        let plan = filled(
            include_str!("../../assets/layout_features_prompt.txt"),
            &facts,
        );
        let scene = filled(
            &filled(
                include_str!("../../assets/layout_scene_prompt.txt").trim(),
                &facts[..3],
            ),
            &[
                ("layout_selection", &pretty(layout.json())),
                ("selected_layout", &pretty(&card)),
            ],
        );
        let mut form: Value =
            serde_json::from_str(include_str!("../../assets/layout_scene_schema.json"))
                .expect("the scene schema must decode");
        form["properties"]["panels"]
            .as_object_mut()
            .expect("the scene schema must describe panels")
            .remove("maxItems");
        assert_eq!(
            desk.asked,
            [
                SceneQuestion::new(
                    plan,
                    registry
                        .feature_schema()
                        .expect("the registry must describe page plans")
                )
                .planning(),
                SceneQuestion::new(scene, form),
            ],
            "the built-in author asked something its prompt and schema files do not say"
        );
    }

    /// List the places of all words a form requires, the ones the page plan settles apart.
    fn required(form: &Value, place: &str) -> Vec<(String, bool)> {
        let inside = form["required"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .flat_map(|word| {
                let place = format!("{place}/{word}");
                let settled = SETTLED.contains(&word);
                let below = if settled {
                    Vec::new()
                } else {
                    required(&form["properties"][word], &place)
                };
                [(place, settled)].into_iter().chain(below)
            });
        let items = form
            .get("items")
            .map(|items| required(items, &format!("{place}/0")))
            .unwrap_or_default();
        inside.chain(items).collect()
    }

    #[test]
    fn an_answer_of_the_built_in_author_cannot_leave_out_what_the_page_plan_does_not_settle() {
        let answer: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/composer-boundaries/revive-a0.expected.json"
        ))
        .expect("the prepared scene must decode");
        let form = scene_schema().expect("the scene schema must decode");
        let words = required(&form, "");
        let refused = words
            .iter()
            .map(|(place, _)| {
                let (parent, word) = place.rsplit_once('/').expect("a place must have a parent");
                let mut answer = answer.clone();
                answer
                    .pointer_mut(parent)
                    .and_then(Value::as_object_mut)
                    .expect("the prepared scene must hold every word")
                    .remove(word);
                (place.clone(), complete(&answer, &form, "scene").is_ok())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            refused, words,
            "a short answer became a scene, or a word the page plan settles cost the scene"
        );
    }
}
