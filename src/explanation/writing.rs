//! Bounded write, repair, edit, and review transaction over an injected provider.

use anyhow::Result;
use serde::Serialize;
use sha2::{Digest, Sha256};
use unicode_segmentation::UnicodeSegmentation;

use super::{Card, Example, Language, Parts, judge, tidy};
use crate::prompt::PromptTemplate;

/// The model boundary for an explanation request, including edits and repairs.
pub trait Writer {
    /// Return one response, propagating transport and provider failures.
    fn ask(&mut self, prompt: String) -> Result<String>;
}

/// Select creation or revision independently of the retained metadata draft.
#[derive(Clone, Copy, Debug)]
pub enum Operation {
    /// Explain a newly generated card, including every repair and editor pass.
    Create,
    /// Revisit an existing card, even when its correction note is empty.
    Revise,
}

impl Operation {
    /// Name the operation in every request of its transaction.
    fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Revise => "revise",
        }
    }

    /// Tell the writer how much the retained text is worth.
    fn draft(self) -> &'static str {
        match self {
            Self::Create => {
                "a draft that was made together with the card. It had to fill every section, so a good part of it says nothing. A fact from it is welcome when you know it to be true and would have chosen it yourself"
            }
            Self::Revise => {
                "the explanation that is being replaced. A fact from it is welcome when you know it to be true and \"request\" does not go against it"
            }
        }
    }
}

/// Facts and the learner's request for one explanation transaction.
#[derive(Clone, Debug, Serialize)]
pub struct Input {
    #[serde(flatten)]
    card: Card,
    sentence_known: String,
    old: String,
    request: String,
}

impl Input {
    /// Bind the approved card to its metadata draft and optional learner request.
    #[must_use]
    pub fn new(card: Card, sentence_known: String, old: String, request: String) -> Self {
        Self {
            card,
            sentence_known,
            old,
            request,
        }
    }
}

/// Fully interpolated immutable instructions for one explanation transaction.
#[derive(Clone, Debug)]
pub struct Task {
    input: Input,
    prompts: Prompts,
    stamp: String,
    draft_words: Option<String>,
}

#[derive(Clone, Debug)]
struct Prompts {
    writer: String,
    editor: String,
}

impl Task {
    /// Prepare a fresh explanation while retaining its metadata draft as input.
    pub fn from_input(input: Input, language: &Language) -> Result<Self> {
        Self::from_operation(input, language, Operation::Create)
    }

    /// Render a declared operation without inferring it from draft or request text.
    pub fn from_operation(input: Input, language: &Language, operation: Operation) -> Result<Self> {
        let draft_words =
            matches!(operation, Operation::Create).then(|| format!(" {} ", words(&input.old)));
        let shared = substitutions(language);
        let render = |template, values: &[(&str, String)]| -> Result<String> {
            let instructions = PromptTemplate::new(template).render(values)?;
            Ok(format!(
                "{instructions}\n\nOperation: {}.",
                operation.name()
            ))
        };
        let editor = render(include_str!("../../assets/explanation_edit.txt"), &shared)?;
        let writer = render(
            include_str!("../../assets/explanation_task.txt"),
            &[shared, vec![("{old_role}", operation.draft().into())]].concat(),
        )?;
        let stamp = Sha256::digest(format!("{writer}\n{editor}"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self {
            input,
            prompts: Prompts { writer, editor },
            stamp,
            draft_words,
        })
    }

    /// Identify the exact rendered assignment without including card facts or secrets.
    #[must_use]
    pub fn stamp(&self) -> &str {
        &self.stamp
    }

    fn copied(&self, example: &Example) -> bool {
        let Some(draft) = &self.draft_words else {
            return false;
        };
        let learning = words(&example.text);
        let reader = words(&example.translation);
        !learning.is_empty()
            && !reader.is_empty()
            && (draft.contains(&format!(" {learning} {reader} "))
                || draft.contains(&format!(" {reader} {learning} "))
                || (shortened_ending(
                    &words(&self.input.card.sentence),
                    &learning,
                    Some(&self.input.card.term),
                ) && shortened_ending(&words(&self.input.sentence_known), &reader, None)))
    }

    /// Remove illustrations that repeat the retained draft in both languages.
    fn omit_copies(&self, parts: &mut Parts) {
        for example in parts.examples_mut() {
            if self.copied(example) {
                example.omit();
            }
        }
    }

    fn prompt(
        &self,
        instructions: &str,
        review: Option<(&Parts, &Language)>,
        fails: &[String],
    ) -> Result<String> {
        let mut prompt = format!(
            "{instructions}\n\nCard input:\n{}",
            serde_json::to_string_pretty(&self.input)?
        );
        if let Some((parts, language)) = review {
            prompt.push_str(&format!("\n\nRead the card as it will appear to the learner. If a list puts unlike things after the same dash, keep just one natural completion. If a sentence about how to say a phrase has no natural subject or verb in the reader language, show the phrase directly. Preserve who acts and whether the action is complete in every example translation.\n{}",
                super::compose(parts, language)));
            if self.input.card.senses.len() > 1 {
                let rows: Vec<_> = self.input.card.senses.iter().filter_map(|sense| {
                    let row = parts.meanings.iter().find(|row| row.from == sense.number)?;
                    Some(serde_json::json!({"number":sense.number, "approved":sense.understanding,
                        "head":row.head, "note":row.note}))
                }).collect();
                prompt.push_str(&format!("\n\nCheck every proposed note against its own approved sense. Remove any item from a different sense, including a literal image suggested by the term. Keep the row and its number.\nReviewed row check:\n{}", serde_json::to_string(&rows)?));
            }
            prompt.push_str(&format!(
                "\n\nWriter's JSON:\n{}",
                serde_json::to_string(parts)?
            ));
        }
        if !fails.is_empty() {
            prompt.push_str(&format!("\n\nYour answer breaks these rules:\n- {}\nAnswer again with the whole JSON. Change only what is needed to fix them and keep every other rule. A fix must leave a whole natural phrase, never a cut-off one.", fails.join("\n- ")));
        }
        Ok(prompt)
    }
}

fn words(text: &str) -> String {
    text.unicode_words()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn shortened_ending(sentence: &str, example: &str, term: Option<&str>) -> bool {
    let source: Vec<_> = sentence.split_whitespace().collect();
    let illustration: Vec<_> = example.split_whitespace().collect();
    let shared = source
        .iter()
        .rev()
        .zip(illustration.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if shared < 2 || illustration.len() - shared > 2 || source.len() < illustration.len() + 2 {
        return false;
    }
    term.is_none_or(|term| {
        let normalized = words(term);
        let anchor: Vec<_> = normalized.split_whitespace().collect();
        !anchor.is_empty()
            && shared > anchor.len()
            && illustration[illustration.len() - shared..]
                .windows(anchor.len())
                .any(|phrase| phrase == anchor.as_slice())
    })
}

/// Fill the reader's language, headings, quotation marks and measure of a sentence.
fn substitutions(language: &Language) -> Vec<(&'static str, String)> {
    let [open, close] = &language.context.quotes;
    let [meaning, place, limits, nuance] = language
        .context
        .headers
        .each_ref()
        .map(|head| head.trim_end_matches('.').to_string());
    let length = if language.names.examples.worded() {
        "A sentence has up to fifteen words."
    } else {
        "No sentence is longer than one short line of text."
    };
    vec![
        ("{known}", language.names.reader.clone()),
        ("{learning}", language.names.learning.clone()),
        ("{open}", open.clone()),
        ("{close}", close.clone()),
        ("{meaning}", meaning),
        ("{where}", place),
        ("{limits}", limits),
        ("{nuance}", nuance),
        ("{sentence_length}", length.into()),
    ]
}

fn ask(writer: &mut impl Writer, prompt: String) -> Result<Option<Parts>> {
    let raw = writer.ask(prompt)?;
    let raw = raw
        .trim()
        .strip_prefix("```json")
        .or_else(|| raw.trim().strip_prefix("```"))
        .and_then(|text| text.trim().strip_suffix("```"))
        .unwrap_or(raw.trim());
    Ok(serde_json::from_str::<Parts>(raw)
        .ok()
        .map(|parts| tidy(&parts)))
}

fn phrases(text: &str, language: &Language) -> Vec<String> {
    use unicode_script::UnicodeScript;
    static MARKERS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new("⟦([^⟦⟧]*)⟧").expect("invariant: learning marker pattern must compile")
    });
    let rendered = super::layout::mark(&super::quote(text, language), language);
    let explicit = MARKERS.captures_iter(text).filter(|hit| {
        !hit[1]
            .chars()
            .any(|ch| language.learning.contains(&ch.script()))
    });
    MARKERS
        .captures_iter(&rendered)
        .chain(explicit)
        .map(|hit| format!("⟦{}⟧", hit[1].trim()))
        .collect()
}

fn added_phrases(
    current: &Parts,
    edited: &Parts,
    language: &Language,
) -> std::collections::BTreeSet<String> {
    let mut added = std::collections::BTreeSet::new();
    for (before, after) in current
        .strings()
        .into_iter()
        .zip(edited.strings())
        .filter(|(before, after)| before != after)
    {
        let mut original = phrases(before, language);
        for phrase in phrases(after, language) {
            if let Some(index) = original.iter().position(|word| word == &phrase) {
                original.swap_remove(index);
            } else {
                added.insert(phrase);
            }
        }
    }
    added
}

fn preserves(current: &Parts, edited: &Parts, language: &Language) -> bool {
    added_phrases(current, edited, language).is_empty()
        && current
            .meanings
            .iter()
            .map(|line| &line.from)
            .eq(edited.meanings.iter().map(|line| &line.from))
        && current.sections().into_iter().zip(edited.sections()).all(
            |((_, _, before), (_, _, after))| after.text.is_empty() || before.text == after.text,
        )
}

fn revision(original: &Parts, edited: &Parts) -> Parts {
    let mut source = original.clone();
    for (before, after) in [
        (&mut source.r#where.example, &edited.r#where.example),
        (&mut source.limits.example, &edited.limits.example),
        (&mut source.nuance.example, &edited.nuance.example),
    ] {
        if before.text != after.text {
            before.text.clear();
            before.translation.clear();
        }
    }
    source
}

/// Write and edit with at most two repairs, rejecting edits that change learning text.
pub fn write(writer: &mut impl Writer, task: &Task, language: &Language) -> Result<Option<Parts>> {
    let count = if task.input.card.senses.is_empty() {
        task.input
            .card
            .translation
            .split(';')
            .filter(|group| !group.trim().is_empty())
            .count()
    } else {
        task.input.card.senses.len()
    };
    if count > 5 {
        return Ok(None);
    }
    let Some(mut current) = ask(writer, task.prompt(&task.prompts.writer, None, &[])?)? else {
        return Ok(None);
    };
    let (mut fails, _) = judge(&task.input.card, &current, language).into_parts();
    for (section, _, example) in current.sections() {
        if task.copied(example) {
            fails.push(format!("{section} example: the bilingual illustration copies the draft or shortens the same action in both card sentences. Show the term in a different situation, using a different action or context, and translate that example independently, or omit it"));
        }
    }
    if !fails.is_empty()
        && let Some(fixed) = ask(
            writer,
            task.prompt(&task.prompts.writer, Some((&current, language)), &fails)?,
        )?
    {
        current = fixed;
    }
    if let Some(edited) = ask(
        writer,
        task.prompt(&task.prompts.editor, Some((&current, language)), &[])?,
    )? {
        let accepted = judge(&task.input.card, &current, language)
            .into_parts()
            .0
            .is_empty();
        let intact = !accepted || preserves(&current, &edited, language);
        let original = current;
        current = edited;
        let (mut fails, _) = judge(&task.input.card, &current, language).into_parts();
        if !intact {
            fails.push("learning language: the editor changed the learning text; the supplied JSON is the original writer response, preserve its marked phrases and example texts exactly while editing only the reader prose".into());
            fails.push("editing: any example the editor rewrote or removed is now empty in the supplied JSON; keep it empty, do not restore the original or add a replacement; keep every from and the row order, qualify only an ambiguous first head with its sentence object, and correct the notes without merging senses".into());
            let added = added_phrases(&original, &current, language);
            if !added.is_empty() {
                let allowed: std::collections::BTreeSet<_> = original
                    .strings()
                    .into_iter()
                    .flat_map(|text| phrases(text, language))
                    .collect();
                fails.push(format!(
                    "learning language: these phrases were added or repeated in a different field: {}; original phrases allowed in their original fields: {}; preserve spelling and capitalization exactly, rephrase the reader prose around them or remove the optional section",
                    added.into_iter().collect::<Vec<_>>().join(", "),
                    allowed.into_iter().collect::<Vec<_>>().join(", ")
                ));
            }
        }
        if !fails.is_empty() {
            let source = if intact {
                current.clone()
            } else {
                revision(&original, &current)
            };
            if let Some(fixed) = ask(
                writer,
                task.prompt(&task.prompts.editor, Some((&source, language)), &fails)?,
            )? {
                if accepted && !preserves(&original, &fixed, language) {
                    return Ok(None);
                }
                current = fixed;
            } else if !intact {
                return Ok(None);
            }
        }
    }
    task.omit_copies(&mut current);
    let (fails, _) = judge(&task.input.card, &current, language).into_parts();
    Ok(fails.is_empty().then_some(current))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Card, Input, Language, Operation, Prompts, Task, substitutions};
    use crate::languages::{LanguagePromptExamples, explanation_scripts, prompt_scripted};

    struct Replies {
        answers: std::collections::VecDeque<String>,
    }

    struct Feedback {
        answers: std::collections::VecDeque<String>,
        diagnosis: String,
    }

    struct Revision {
        answers: std::collections::VecDeque<String>,
        editor: String,
        reviewed: bool,
    }

    impl super::Writer for Revision {
        fn ask(&mut self, prompt: String) -> anyhow::Result<String> {
            if let Some(answer) = self.answers.pop_front() {
                return Ok(answer);
            }
            self.reviewed = prompt.starts_with(&self.editor);
            let (_, source) = prompt.split_once("Writer's JSON:\n").unwrap();
            let (source, _) = source
                .split_once("\n\nYour answer breaks these rules:")
                .unwrap();
            Ok(source.into())
        }
    }

    impl super::Writer for Feedback {
        fn ask(&mut self, prompt: String) -> anyhow::Result<String> {
            if let Some((_, diagnosis)) = prompt.split_once("Your answer breaks these rules:") {
                self.diagnosis = diagnosis.to_string();
            }
            self.answers
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected extra feedback request"))
        }
    }

    impl super::Writer for Replies {
        fn ask(&mut self, _prompt: String) -> anyhow::Result<String> {
            self.answers
                .pop_front()
                .ok_or_else(|| anyhow::anyhow!("unexpected extra quality request"))
        }
    }

    #[test]
    fn quality_editing_cannot_corrupt_learning_phrases_or_examples() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/quality.json"
        ))
        .unwrap();
        let corrupted = cases[4..]
            .iter()
            .filter(|case| {
                let job = &case["job"];
                let language = Language::from_codes(
                    job["known"].as_str().unwrap(),
                    job["learning"].as_str().unwrap(),
                )
                .unwrap();
                let task = Task::from_input(
                    Input::new(
                        serde_json::from_value(job["card"].clone()).unwrap(),
                        job["sentence_known"].as_str().unwrap().into(),
                        String::new(),
                        String::new(),
                    ),
                    &language,
                )
                .unwrap();
                let answers = case["attempts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .chain(std::iter::once(&case["attempts"][0]))
                    .map(serde_json::Value::to_string)
                    .collect();
                let mut writer = Replies { answers };
                let expected =
                    super::tidy(&serde_json::from_value(case["attempts"][0].clone()).unwrap());
                super::write(&mut writer, &task, &language).unwrap() != Some(expected)
            })
            .map(|case| case["job"]["id"].clone())
            .collect::<Vec<_>>();
        assert!(
            corrupted.is_empty(),
            "editor corrupted previously valid learning text: {corrupted:?}"
        );
    }

    #[test]
    fn quality_editing_cannot_discard_safe_reader_changes_or_section_removal() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/quality.json"
        ))
        .unwrap();
        let original = cases[4]["attempts"][0].clone();
        let mut rewritten = original.clone();
        rewritten["where"]["text"] = serde_json::json!(
            original["where"]["text"]
                .as_str()
                .unwrap()
                .replace("Za stolom", "Za ručkom")
        );
        let mut removed = original.clone();
        removed["nuance"] =
            serde_json::json!({"text":"", "why":"", "example":{"text":"", "translation":""}});
        let language = Language::from_codes("sr", "fa").unwrap();
        let job = &cases[4]["job"];
        let task = Task::from_input(
            Input::new(
                serde_json::from_value(job["card"].clone()).unwrap(),
                job["sentence_known"].as_str().unwrap().into(),
                String::new(),
                String::new(),
            ),
            &language,
        )
        .unwrap();
        let lost = [rewritten, removed]
            .into_iter()
            .filter(|edited| {
                let mut writer = Replies {
                    answers: [original.to_string(), edited.to_string()].into(),
                };
                super::write(&mut writer, &task, &language).unwrap()
                    != Some(super::tidy(
                        &serde_json::from_value(edited.clone()).unwrap(),
                    ))
            })
            .count();
        assert_eq!(
            lost, 0,
            "safe reader editing or unsupported-section removal was discarded"
        );
    }

    #[test]
    fn quality_learning_corruption_cannot_survive_a_failed_editor_repair() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/quality.json"
        ))
        .unwrap();
        let accepted = cases[4..]
            .iter()
            .flat_map(|case| {
                let job = &case["job"];
                let language = Language::from_codes(
                    job["known"].as_str().unwrap(),
                    job["learning"].as_str().unwrap(),
                )
                .unwrap();
                let task = Task::from_input(
                    Input::new(
                        serde_json::from_value(job["card"].clone()).unwrap(),
                        job["sentence_known"].as_str().unwrap().into(),
                        String::new(),
                        String::new(),
                    ),
                    &language,
                )
                .unwrap();
                [case["attempts"][1].to_string(), "unparsed".into()]
                    .into_iter()
                    .map(move |repair| {
                        let mut writer = Replies {
                            answers: [
                                case["attempts"][0].to_string(),
                                case["attempts"][1].to_string(),
                                repair,
                            ]
                            .into(),
                        };
                        super::write(&mut writer, &task, &language)
                            .unwrap()
                            .is_some()
                    })
            })
            .any(|accepted| accepted);
        assert!(
            !accepted,
            "an unrepaired editor change installed corrupt learning text"
        );
    }

    #[test]
    fn quality_editing_cannot_reject_removal_or_reordering_of_unchanged_phrases() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/editor_deletions.json"
        ))
        .unwrap();
        let rejected = cases
            .iter()
            .filter(|case| {
                let job = &case["job"];
                let language = Language::from_codes(
                    job["known"].as_str().unwrap(),
                    job["learning"].as_str().unwrap(),
                )
                .unwrap();
                let task = Task::from_input(
                    Input::new(
                        serde_json::from_value(job["card"].clone()).unwrap(),
                        job["sentence_known"].as_str().unwrap().into(),
                        String::new(),
                        String::new(),
                    ),
                    &language,
                )
                .unwrap();
                let mut writer = Replies {
                    answers: case["attempts"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(serde_json::Value::to_string)
                        .collect(),
                };
                super::write(&mut writer, &task, &language)
                    .unwrap()
                    .is_none()
            })
            .count();
        assert_eq!(
            rejected, 0,
            "safe deletion or reordering of unchanged learning phrases was rejected"
        );
    }

    #[test]
    fn quality_quote_normalization_cannot_discard_an_unchanged_learning_phrase() {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/marker_edits.json"
        ))
        .unwrap();
        let language = Language::from_codes("ru", "en").unwrap();
        let task = Task::from_input(
            Input::new(
                serde_json::from_value(case["job"]["card"].clone()).unwrap(),
                case["job"]["sentence_known"].as_str().unwrap().into(),
                String::new(),
                String::new(),
            ),
            &language,
        )
        .unwrap();
        let mut writer = Replies {
            answers: case["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .map(serde_json::Value::to_string)
                .collect(),
        };
        let expected = super::tidy(&serde_json::from_value(case["attempts"][1].clone()).unwrap());
        assert_eq!(
            super::write(&mut writer, &task, &language).ok().flatten(),
            Some(expected),
            "changing quotation syntax discarded an unchanged learning phrase"
        );
    }

    #[test]
    fn quality_quote_normalization_cannot_hide_a_changed_learning_word() {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/marker_edits.json"
        ))
        .unwrap();
        let current = serde_json::from_value(case["attempts"][0].clone()).unwrap();
        let mut edited: super::Parts = serde_json::from_value(case["attempts"][1].clone()).unwrap();
        edited.nuance.text = edited.nuance.text.replace("sweet", "sweat");
        assert!(
            !super::preserves(&current, &edited, &language("ru", "en")),
            "a real word change escaped through quotation normalization"
        );
    }

    #[test]
    fn quality_repair_feedback_cannot_hide_the_changed_learning_phrase() {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/editor_case.json"
        ))
        .unwrap();
        let language = language("ru", "en");
        let task = Task::from_input(
            Input::new(
                serde_json::from_value(case["job"]["card"].clone()).unwrap(),
                case["job"]["sentence_known"].as_str().unwrap().into(),
                String::new(),
                String::new(),
            ),
            &language,
        )
        .unwrap();
        let mut writer = Feedback {
            answers: case["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .map(serde_json::Value::to_string)
                .collect(),
            diagnosis: String::new(),
        };
        super::write(&mut writer, &task, &language).unwrap();
        assert!(
            ["⟦suite⟧", "⟦Suite⟧"]
                .iter()
                .all(|phrase| writer.diagnosis.contains(phrase)),
            "repair feedback hid the changed phrase or the original spelling"
        );
    }

    #[test]
    fn quality_reader_repair_cannot_change_accepted_learning_text() {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/editor_repair.json"
        ))
        .unwrap();
        let language = language("ru", "en");
        let task = Task::from_input(
            Input::new(
                serde_json::from_value(case["job"]["card"].clone()).unwrap(),
                case["job"]["sentence_known"].as_str().unwrap().into(),
                String::new(),
                String::new(),
            ),
            &language,
        )
        .unwrap();
        let mut writer = Replies {
            answers: case["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .map(serde_json::Value::to_string)
                .collect(),
        };
        assert!(
            super::write(&mut writer, &task, &language)
                .unwrap()
                .is_none(),
            "repairing reader prose bypassed protection of accepted learning text"
        );
    }

    #[test]
    fn quality_editor_repair_cannot_resurrect_a_replaced_example() {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/editor_sense.json"
        ))
        .unwrap();
        let language = language("ru", "en");
        let task = Task::from_input(
            Input::new(
                serde_json::from_value(case["job"]["card"].clone()).unwrap(),
                case["job"]["sentence_known"].as_str().unwrap().into(),
                String::new(),
                String::new(),
            ),
            &language,
        )
        .unwrap();
        let mut writer = Revision {
            answers: case["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .take(2)
                .map(serde_json::Value::to_string)
                .collect(),
            editor: task.prompts.editor.clone(),
            reviewed: false,
        };
        let mut expected: super::Parts =
            serde_json::from_value(case["attempts"][0].clone()).unwrap();
        expected.r#where.example.text.clear();
        expected.r#where.example.translation.clear();
        let result = super::write(&mut writer, &task, &language).unwrap();
        assert_eq!(
            (result, writer.reviewed),
            (Some(expected), true),
            "a repeated writer restored an example the editor tried to replace"
        );
    }

    #[test]
    fn fresh_cards_cannot_treat_metadata_prose_as_an_existing_explanation() {
        let language = language("es", "fa");
        let mut input = task(&language).input;
        input.old = "unverified draft".into();
        let creation = Task::from_input(input.clone(), &language).unwrap();
        let revision = Task::from_operation(input, &language, super::Operation::Revise).unwrap();
        let roles = [&creation, &revision].map(|task| {
            let Prompts { writer, editor } = &task.prompts;
            [
                writer.contains("a draft that was made together with the card"),
                writer.contains("the explanation that is being replaced"),
                [writer, editor]
                    .iter()
                    .all(|role| role.ends_with("Operation: create.")),
                [writer, editor]
                    .iter()
                    .all(|role| role.ends_with("Operation: revise.")),
            ]
        });
        assert_eq!(
            roles,
            [[true, false, true, false], [false, true, false, true]],
            "creation and revision assigned the same authority to metadata prose"
        );
    }

    fn metadata_example() -> (Input, super::Parts) {
        let case: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/explanation/metadata_example.json"
        ))
        .unwrap();
        let source = &case["input"];
        let input = Input::new(
            serde_json::from_value(source.clone()).unwrap(),
            source["sentence_known"].as_str().unwrap().into(),
            source["old"].as_str().unwrap().into(),
            String::new(),
        );
        (
            input,
            serde_json::from_value(case["parts"].clone()).unwrap(),
        )
    }

    #[test]
    fn a_short_example_cannot_replace_the_subject_and_repeat_both_sentence_endings() {
        let language = language("ru", "en");
        let (mut input, _) = metadata_example();
        input.card.term = "skyward".into();
        input.card.sentence = "The hawk spread its wings and soared skyward.".into();
        input.sentence_known = "Ястреб расправил крылья и взмыл ввысь.".into();
        let task = Task::from_input(input, &language).unwrap();
        let flags = [
            ("The eagle soared skyward.", "Орёл взмыл ввысь."),
            ("The eagle looked skyward.", "Орёл посмотрел в небо."),
            (
                "At dawn they soared skyward.",
                "На рассвете они поднялись в небо.",
            ),
        ]
        .map(|(text, translation)| {
            task.copied(&super::Example {
                text: text.into(),
                translation: translation.into(),
            })
        });
        assert_eq!(
            flags,
            [true, false, false],
            "the card accepted the same short bilingual action or discarded an independent example"
        );
    }

    #[test]
    fn a_fresh_card_cannot_publish_a_bilingual_example_copied_from_its_metadata_draft() {
        let language = language("ru", "en");
        let (input, mut parts) = metadata_example();
        let task = Task::from_input(input, &language).unwrap();
        let mut writer = Replies {
            answers: vec![serde_json::to_string(&parts).unwrap(); 4].into(),
        };
        parts.nuance.example.text.clear();
        parts.nuance.example.translation.clear();
        assert_eq!(
            super::write(&mut writer, &task, &language).unwrap(),
            Some(parts),
            "the complete copied bilingual example survived the fresh-card transaction"
        );
    }

    #[test]
    fn a_corrected_reader_translation_cannot_be_discarded_with_the_copied_example() {
        let language = language("ru", "en");
        let (input, mut parts) = metadata_example();
        let task = Task::from_input(input, &language).unwrap();
        let first = serde_json::to_string(&parts).unwrap();
        parts.nuance.example.translation = "Они всего лишь мелкие сошки.".into();
        let fixed = serde_json::to_string(&parts).unwrap();
        let mut writer = Replies {
            answers: [first, fixed.clone(), fixed].into(),
        };
        assert_eq!(
            super::write(&mut writer, &task, &language).unwrap(),
            Some(parts),
            "the writer lost an independently translated example"
        );
    }

    #[test]
    fn a_revision_cannot_lose_its_existing_bilingual_example_to_the_freshness_check() {
        let language = language("ru", "en");
        let (input, parts) = metadata_example();
        let task = Task::from_operation(input, &language, super::Operation::Revise).unwrap();
        let answer = serde_json::to_string(&parts).unwrap();
        let mut writer = Replies {
            answers: [answer.clone(), answer].into(),
        };
        assert_eq!(
            super::write(&mut writer, &task, &language).unwrap(),
            Some(parts),
            "the editor discarded a pre-existing example from a requested revision"
        );
    }

    #[test]
    fn an_editor_cannot_review_a_later_note_against_the_first_or_literal_sense() {
        let (input, parts) = metadata_example();
        let language = language("ru", "en");
        let task = Task::from_input(input, &language).unwrap();
        let prompt = task
            .prompt(&task.prompts.editor, Some((&parts, &language)), &[])
            .unwrap();
        let rows: Option<Vec<serde_json::Value>> = prompt
            .split_once("Reviewed row check:\n")
            .and_then(|(_, tail)| {
                serde_json::Deserializer::from_str(tail)
                    .into_iter::<Vec<serde_json::Value>>()
                    .next()?
                    .ok()
            });
        assert_eq!(
            rows.and_then(|rows| rows.get(1).cloned()),
            Some(
                serde_json::json!({"number": "2", "approved": "малыши", "head": "малыши", "note": "дети или мальки рыб"})
            ),
            "the editor was never asked to reconcile the fish gloss with the specific reviewed row"
        );
    }

    #[test]
    fn a_copyeditor_cannot_miss_the_rendered_head_and_note_the_reader_sees() {
        let (input, parts) = metadata_example();
        let language = language("ru", "en");
        let task = Task::from_input(input, &language).unwrap();
        let prompt = task
            .prompt(&task.prompts.editor, Some((&parts, &language)), &[])
            .unwrap();
        assert!(
            prompt.contains(&super::super::compose(&parts, &language)),
            "the copyeditor only saw disconnected JSON fields instead of the actual reader text"
        );
    }

    fn examples() -> BTreeMap<String, LanguagePromptExamples> {
        serde_json::from_str(include_str!("../../assets/prompt_examples.json")).unwrap()
    }

    fn language(known: &str, learning: &str) -> Language {
        let profile = crate::languages::catalog();
        let sample = examples().remove(known).unwrap();
        Language {
            context: sample.explanation(),
            known: explanation_scripts(known),
            learning: explanation_scripts(learning),
            names: super::super::Names {
                reader: profile.item(known).unwrap().prompt,
                learning: profile.item(learning).unwrap().prompt,
                examples: sample,
            },
        }
    }

    fn task(language: &Language) -> Task {
        Task::from_input(
            Input::new(
                Card::new(
                    "chat".into(),
                    "cat".into(),
                    "Le chat dort.".into(),
                    Vec::new(),
                ),
                String::new(),
                String::new(),
                String::new(),
            ),
            language,
        )
        .unwrap()
    }

    fn pairs(readers: &[&str]) -> Vec<String> {
        let samples = examples();
        let mut faults = Vec::new();
        for known in readers {
            let mut baseline = None;
            for learning in samples.keys().filter(|code| code.as_str() != *known) {
                let mut language = language(known, learning);
                if let Some(field) = language
                    .names
                    .examples
                    .guidance()
                    .fault(known, language.names.examples.worded())
                {
                    faults.push(format!("{known}->{learning}: invalid {field}"));
                    continue;
                }
                let task = task(&language);
                let both = format!("{}\n{}", task.prompts.writer, task.prompts.editor);
                if !prompt_scripted(&both, known) {
                    faults.push(format!("{known}->{learning}: foreign script"));
                }
                let own = &language.context.headers;
                for (other, sample) in samples.iter().filter(|(code, _)| code.as_str() != *known) {
                    for (field, phrase) in sample.guidance().phrases() {
                        if both.contains(phrase) {
                            faults.push(format!("{known}->{learning}: {other}.{field} leaked"));
                        }
                    }
                    for head in sample.explanation().headers {
                        let head = head.trim_end_matches('.');
                        if both.contains(head) && !own.iter().any(|title| title.contains(head)) {
                            faults.push(format!("{known}->{learning}: {other} heading leaked"));
                        }
                    }
                }
                if both.lines().any(|line| line.ends_with([' ', '\t'])) || both.contains("\n\n\n") {
                    faults.push(format!("{known}->{learning}: dangling whitespace"));
                }
                language.names.learning = "TARGET_NAME".into();
                let normalized = task_with_target(&language);
                if baseline.as_ref().is_some_and(|base| base != &normalized) {
                    faults.push(format!(
                        "{known}->{learning}: learning language changed more than its name"
                    ));
                }
                baseline = Some(normalized);
            }
        }
        faults
    }

    fn task_with_target(language: &Language) -> (String, String) {
        let task = task(language);
        (task.prompts.writer, task.prompts.editor)
    }

    #[test]
    fn seed_readers_cannot_leak_examples_across_sixty_pairs() {
        let faults = pairs(&["ru", "en"]);
        assert!(
            faults.is_empty(),
            "seed reader prompts broke their language policy: {faults:#?}"
        );
    }

    #[test]
    fn every_reader_cannot_leak_examples_across_all_930_pairs() {
        let samples = examples();
        let readers = samples.keys().map(String::as_str).collect::<Vec<_>>();
        let faults = pairs(&readers);
        assert!(
            faults.is_empty(),
            "the 930-pair prompt catalog broke its language policy: {faults:#?}"
        );
    }

    #[test]
    fn explanation_prompts_cannot_lose_the_readers_headings_across_all_930_pairs() {
        let samples = examples();
        let slot = regex::Regex::new(r"\{[a-z_]+\}").unwrap();
        let mut faults = Vec::new();
        for known in samples.keys() {
            for learning in samples.keys().filter(|code| *code != known) {
                let language = language(known, learning);
                let [open, close] = &language.context.quotes;
                let task = task(&language);
                for role in [&task.prompts.writer, &task.prompts.editor] {
                    let titled = language.context.headers.iter().all(|head| {
                        role.contains(&format!(
                            "\n- {open}{}{close}: ",
                            head.trim_end_matches('.')
                        ))
                    });
                    if !titled || slot.is_match(role) {
                        faults.push(format!("{known}->{learning}"));
                    }
                }
            }
        }
        assert!(
            faults.is_empty(),
            "a prompt lost a section heading of its reader or kept an unfilled slot: {faults:?}"
        );
    }

    #[test]
    fn explanation_prompts_cannot_carry_ready_made_examples_for_any_pair() {
        let samples = examples();
        let mut faults = Vec::new();
        for (known, sample) in &samples {
            for learning in samples.keys().filter(|code| *code != known) {
                let task = task(&language(known, learning));
                for role in [&task.prompts.writer, &task.prompts.editor] {
                    faults.extend(
                        sample
                            .guidance()
                            .phrases()
                            .into_iter()
                            .filter(|(_, phrase)| role.contains(phrase))
                            .map(|(field, _)| format!("{known}->{learning}: {field}")),
                    );
                }
            }
        }
        assert!(
            faults.is_empty(),
            "a prompt supplied ready-made wording to imitate: {faults:?}"
        );
    }

    #[test]
    fn templates_and_sense_rules_cannot_embed_language_samples() {
        let length = ["en", "ja"].map(|known| {
            substitutions(&language(known, "fr"))
                .into_iter()
                .find_map(|(slot, value)| (slot == "{sentence_length}").then_some(value))
                .unwrap()
        });
        let sources = [
            include_str!("../../assets/explanation_task.txt"),
            include_str!("../../assets/explanation_edit.txt"),
            Operation::Create.draft(),
            Operation::Revise.draft(),
        ]
        .into_iter()
        .chain(length.iter().map(String::as_str));
        let allowed = [
            "term",
            "translation",
            "sentence",
            "sentence_known",
            "old",
            "senses",
            "request",
            "meanings",
            "head",
            "note",
            "from",
            "literal",
            "where",
            "limits",
            "nuance",
            "why",
            "example",
            "text",
            "",
            ";",
            ",",
            " — ",
            "A, not B",
        ];
        let literals = regex::Regex::new(r#""([^"\n]*)""#).unwrap();
        let markers = regex::Regex::new("⟦([^⟦⟧]*)⟧").unwrap();
        assert!(
            sources.into_iter().all(|source| source
                .chars()
                .all(|ch| !ch.is_alphabetic() || ch.is_ascii())
                && !source.contains(['«', '»', '“', '”'])
                && literals
                    .captures_iter(source)
                    .all(|capture| allowed.contains(&&capture[1]))
                && markers
                    .captures_iter(source)
                    .all(|capture| &capture[1] == " ")),
            "a shared template or its filled instruction embedded a concrete language sample"
        );
    }

    #[test]
    fn sentence_length_cannot_count_words_in_unspaced_languages() {
        let samples = examples();
        let wrong = samples
            .keys()
            .filter(|code| !samples[*code].worded())
            .filter(|code| {
                let language = language(code, "en");
                let task = task(&language);
                !task
                    .prompts
                    .writer
                    .contains("longer than one short line of text")
                    || task.prompts.writer.contains("longer than fourteen words")
                    || !task
                        .prompts
                        .editor
                        .contains("longer than one short line of text")
            })
            .collect::<Vec<_>>();
        assert!(
            wrong.is_empty(),
            "unspaced readers received a word-count instruction: {wrong:?}"
        );
    }
}
