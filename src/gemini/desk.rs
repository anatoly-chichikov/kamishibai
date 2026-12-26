//! The desk where a scene author meets the model.

use anyhow::Result;
use serde_json::Value;

use super::super::protocol::{GenerationConfig, RejectedReply, ThinkingLevel, unfence};
use super::{
    COMPOSER_MAX_OUTPUT_TOKENS, FEATURE_MAX_OUTPUT_TOKENS, GeminiClient, ModelBackend, Transport,
};
use crate::generation::{SceneMode, VisualFailure, VisualResult};
use crate::models::{GenerationStage, SceneDesk, SceneQuestion};
use crate::session::CostRecord;

/// Sends the questions of one scene attempt and remembers the last answer.
pub(super) struct Desk<'a, T, F> {
    client: &'a GeminiClient<T>,
    mode: SceneMode,
    observe: F,
    last: Option<Answer>,
}

/// One answer exactly as the model sent it.
struct Answer {
    source: &'static str,
    finish: String,
    body: String,
}

impl<'a, T, F> Desk<'a, T, F> {
    /// Open the desk for one scene attempt in the world of that attempt.
    pub(super) fn new(client: &'a GeminiClient<T>, mode: SceneMode, observe: F) -> Self {
        Self {
            client,
            mode,
            observe,
            last: None,
        }
    }

    /// Attach the last answer to a failure it led to, so that the attempt archive keeps it and
    /// an early start remembers that it was paid for.
    ///
    /// A question that failed left no answer, and its failure stays as it is.
    pub(super) fn blamed(self, failure: VisualFailure) -> VisualFailure {
        match (failure, self.last) {
            (VisualFailure::Failed(error), Some(answer)) => error
                .context(format!(
                    "{} rejected {} output",
                    answer.source, answer.finish
                ))
                .context(RejectedReply::new(answer.source, answer.body))
                .into(),
            (failure, _) => failure,
        }
    }

    /// Choose the answer format: Gemini gets a schema it supports, an application's own provider any.
    fn format(&self, schema: Value) -> GenerationConfig {
        match self.client.backend {
            ModelBackend::External(_) => GenerationConfig::from_schema(schema),
            ModelBackend::Gemini { .. } => {
                GenerationConfig::json(schema).unwrap_or_else(|_| GenerationConfig::json_mode())
            }
        }
    }
}

impl<T, F> SceneDesk for Desk<'_, T, F>
where
    T: Transport,
    F: FnMut(CostRecord) -> Result<()>,
{
    fn ask(&mut self, question: SceneQuestion) -> VisualResult<String> {
        self.last = None;
        let (stage, prompt, schema) = question.into_parts();
        let (source, ceiling, lost) = match stage {
            GenerationStage::Features => (
                "scene feature extractor",
                FEATURE_MAX_OUTPUT_TOKENS,
                "scene feature extraction request failed",
            ),
            _ => (
                "scene composer",
                COMPOSER_MAX_OUTPUT_TOKENS,
                "scene composition request failed",
            ),
        };
        let prompt = self.client.look.worded(self.mode, prompt)?;
        let format = self
            .format(schema)
            .with_thinking_level(ThinkingLevel::Low)
            .with_max_output_tokens(ceiling);
        let (body, finish) = self
            .client
            .structured_text_observed(stage, prompt, format, &mut self.observe)
            .map_err(|failure| failure.context(lost))?;
        let answer = String::from(unfence(body.trim()));
        self.last = Some(Answer {
            source,
            finish,
            body,
        });
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use anyhow::{Context, bail};
    use serde_json::json;

    use super::*;
    use crate::gemini::{GeminiProfile, HttpTransport, TransportResponse};
    use crate::models::{Look, ModelOutput, ModelProvider, ModelReply, ModelRequest, TextFormat};

    /// Replies in order and remembers the settings every request was sent with.
    struct Script {
        replies: RefCell<Vec<(u16, String)>>,
        settings: RefCell<Vec<Value>>,
    }

    impl Script {
        fn new(replies: Vec<(u16, String)>) -> Self {
            Self {
                replies: RefCell::new(replies),
                settings: RefCell::new(Vec::new()),
            }
        }
    }

    impl Transport for &Script {
        fn post(&self, _url: &str, _key: &str, body: &str) -> Result<TransportResponse> {
            let request: Value = serde_json::from_str(body)?;
            self.settings
                .borrow_mut()
                .push(request["generationConfig"].clone());
            if self.replies.borrow().is_empty() {
                bail!("the wire went dead");
            }
            let (status, body) = self.replies.borrow_mut().remove(0);
            Ok(TransportResponse { status, body })
        }
    }

    fn said(text: &str) -> (u16, String) {
        let reply = json!({"candidates": [{"content": {"parts": [{"text": text}]}, "finishReason": "STOP"}]});
        (200, reply.to_string())
    }

    fn refused() -> (u16, String) {
        let reply =
            json!({"error": {"status": "INVALID_ARGUMENT", "message": "the schema is too deep"}});
        (400, reply.to_string())
    }

    fn question() -> SceneQuestion {
        SceneQuestion::new("Who is on the pier?", form())
    }

    fn form() -> Value {
        json!({"type": "object", "properties": {"who": {"type": "string"}}, "required": ["who"]})
    }

    /// Describe the same answer with a keyword Gemini does not support.
    fn longer_form() -> Value {
        let mut form = form();
        form["properties"]["who"]["minLength"] = json!(1);
        form
    }

    /// Ask these questions one after another and return the last outcome with whatever it is blamed on.
    fn asked(script: &Script, questions: Vec<SceneQuestion>) -> Result<String> {
        let client = GeminiClient::new("offline", script);
        let mut desk = Desk::new(&client, SceneMode::Stock, |_| Ok(()));
        let outcome = questions
            .into_iter()
            .map(|question| desk.ask(question))
            .last()
            .context("a desk needs a question")?;
        outcome.map_err(|failure| desk.blamed(failure).into_error())
    }

    #[test]
    fn an_answer_cannot_reach_the_author_inside_markdown_fences() {
        let script = Script::new(vec![said("```json\n{\"who\": \"a gull\"}\n```")]);
        assert_eq!(
            asked(&script, vec![question()]).expect("one answer must arrive"),
            "{\"who\": \"a gull\"}",
            "the author got the fences or lost the answer with them"
        );
    }

    #[test]
    fn a_failure_cannot_lose_the_answer_it_came_from() {
        let script = Script::new(vec![said("```a gull```")]);
        let client = GeminiClient::new("offline", &script);
        let mut desk = Desk::new(&client, SceneMode::Stock, |_| Ok(()));
        desk.ask(question()).expect("one answer must arrive");
        let failure = desk
            .blamed(anyhow::anyhow!("a gull is not a person").into())
            .into_error();
        assert_eq!(
            failure
                .downcast_ref::<RejectedReply>()
                .map(RejectedReply::body),
            Some("```a gull```"),
            "the attempt archive would not get the answer exactly as the model sent it"
        );
    }

    #[test]
    fn a_failed_question_cannot_be_blamed_on_an_earlier_answer() {
        let script = Script::new(vec![said("{\"who\": \"a gull\"}")]);
        let failure = asked(&script, vec![question().planning(), question()])
            .expect_err("a dead wire must fail");
        assert!(
            failure.downcast_ref::<RejectedReply>().is_none(),
            "a good answer was archived as the reason of a transport failure"
        );
    }

    #[test]
    fn a_refused_schema_cannot_cost_any_author_the_scene() {
        let script = Script::new(vec![refused(), said("{\"who\": \"a gull\"}")]);
        let answered = asked(&script, vec![question()]).is_ok();
        let sent = script
            .settings
            .take()
            .iter()
            .map(|settings| {
                (
                    settings.pointer("/responseFormat/text/schema").cloned(),
                    settings["responseMimeType"].clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            (answered, sent),
            (
                true,
                vec![
                    (Some(form()), Value::Null),
                    (None, json!("application/json"))
                ]
            ),
            "a schema Gemini refused was not left out exactly once"
        );
    }

    #[test]
    fn a_schema_gemini_does_not_support_cannot_reach_it() {
        let script = Script::new(vec![refused()]);
        let question = SceneQuestion::new("Who is on the pier?", longer_form());
        let failed = asked(&script, vec![question]).is_err();
        let sent = script
            .settings
            .take()
            .iter()
            .map(|settings| {
                (
                    settings.get("responseFormat").cloned(),
                    settings["responseMimeType"].clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            (failed, sent),
            (true, vec![(None, json!("application/json"))]),
            "Gemini got a schema it cannot follow, or a question without one was asked twice"
        );
    }

    /// Remembers the answer format of every request.
    struct Provider(std::sync::Mutex<Vec<TextFormat>>);

    impl ModelProvider for Provider {
        fn generate(&self, request: ModelRequest) -> Result<ModelReply> {
            let ModelRequest::Text { options, .. } = request else {
                bail!("a scene question became a request for media");
            };
            self.0
                .lock()
                .expect("the format log must stay available")
                .push(options.into_parts().0);
            Ok(ModelReply::new(
                ModelOutput::Text {
                    text: String::from("{\"who\": \"a gull\"}"),
                    truncated: false,
                },
                CostRecord::unreported("offline"),
            ))
        }
    }

    #[test]
    fn a_schema_gemini_does_not_support_cannot_be_kept_from_an_applications_own_provider() {
        let provider = std::sync::Arc::new(Provider(std::sync::Mutex::new(Vec::new())));
        let client = GeminiClient::<HttpTransport>::from_provider(
            provider.clone(),
            GeminiProfile::external(
                "offline-v1",
                std::sync::Arc::new(crate::gemini::EmbeddedPrompts),
            ),
            Look::default(),
        );
        Desk::new(&client, SceneMode::Stock, |_| Ok(()))
            .ask(SceneQuestion::new("Who is on the pier?", longer_form()))
            .expect("the provider must answer");
        let formats = provider
            .0
            .lock()
            .expect("the format log must stay available")
            .iter()
            .map(|format| match format {
                TextFormat::Schema(schema) => schema.clone(),
                other => json!(format!("{other:?}")),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            formats,
            [longer_form()],
            "an application's own provider did not get the schema of a question"
        );
    }
}
