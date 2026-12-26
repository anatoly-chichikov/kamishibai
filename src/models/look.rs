//! Sockets for the picture: the style that words a scene, the gentle world that retells a refused one,
//! the author that writes the scene, and the rule that judges the drawn page.

use std::fmt;
use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use serde_json::Value;

use super::{MangaStoryboard, PanelGrid, SceneAuthor, SceneDesk, SceneDraft};
use crate::generation::{SceneMode, VisualResult};

/// Words a complete scene as the request for a drawing model.
///
/// Implement this to plug another picture style without editing the core. The core
/// still judges the returned picture; callers include its revision in their cache identity.
/// Experimental embedding API; compatibility is not guaranteed.
pub trait PictureStyle: Send + Sync {
    /// Name this style and its revision.
    fn name(&self) -> &str;

    /// Write the drawing request for one complete materialized scene.
    fn prompt(&self, scene: &Value) -> Result<String>;
}

/// Retells a scene the drawing model refused, in a world safe for any audience.
///
/// Implement this to plug a gentle world. With no world plugged, a refusal is an
/// ordinary failed attempt and no retelling is ever requested.
/// Experimental embedding API; compatibility is not guaranteed.
pub trait SoftWorld: Send + Sync {
    /// Name this world and its revision.
    fn name(&self) -> &str;

    /// Return the lines appended to every scene request of a retelling.
    fn brief(&self) -> &str;

    /// Refuse a retold scene that left this world, given the drawing request the plugged style wrote for it.
    fn admit(&self, scene: &Value, prompt: &str) -> Result<()>;
}

/// Judges the page of a drawn picture: its panels, its frame, its margins.
///
/// Implement this to plug a page requirement of the application in place of the built-in
/// [`PanelGrid`](super::PanelGrid). The rule is asked about every black-and-white page. The paid
/// checks of the meaning follow whatever it answers, and its fault counts in the score of the
/// picture together with theirs. When no attempt is accepted, the card keeps its best page.
///
/// The rule does not silence what the paid checks see of the frame: a page whose frame they call
/// torn is drawn again, and a page on which they see no frame at all is never kept when ink
/// reaches every edge of the paper.
/// Experimental embedding API; compatibility is not guaranteed.
pub trait PageRule: Send + Sync {
    /// Name this rule and its revision.
    fn name(&self) -> &str;

    /// Say what is wrong with a page drawn for this complete scene, or accept it.
    fn fault(&self, scene: &Value, page: &DrawnPage<'_>) -> Option<PageFault>;
}

/// What a page rule found wrong with a page, and how much it matters.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PageFault {
    weight: u32,
    reason: String,
    excusable: bool,
}

impl PageFault {
    /// Weigh one fault from 0 to 40 points of the hundred a picture has, and say it in words.
    ///
    /// From 24 on the page is drawn again; a lighter fault only lowers its score. A heavier
    /// one than 40 counts as 40.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn new(weight: u32, reason: impl Into<String>) -> Self {
        Self {
            weight,
            reason: reason.into(),
            excusable: false,
        }
    }

    /// Let the page pass when the paid check sees a figure step out of its panel on purpose.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn excused_by_breakout(self) -> Self {
        Self {
            excusable: true,
            ..self
        }
    }

    /// Consume the fault into its weight, its reason, and whether a breakout excuses it.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn into_parts(self) -> (u32, String, bool) {
        (self.weight, self.reason, self.excusable)
    }
}

/// One drawn page as a page rule sees it.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Copy)]
pub struct DrawnPage<'a> {
    width: u32,
    height: u32,
    luma: &'a [u8],
}

impl<'a> DrawnPage<'a> {
    /// Bind a page of this many pixels a side to the brightness of each, row by row from the
    /// top left, black at 0.
    /// Experimental embedding API; compatibility is not guaranteed.
    pub fn new(width: u32, height: u32, luma: &'a [u8]) -> Result<Self> {
        let pixels = u64::from(width) * u64::from(height);
        ensure!(
            pixels > 0 && u64::try_from(luma.len())? == pixels,
            "a page of {width}x{height} pixels came with {} brightness values",
            luma.len()
        );
        Ok(Self {
            width,
            height,
            luma,
        })
    }

    /// Consume the page into its width, its height, and the brightness of every pixel.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn into_parts(self) -> (u32, u32, &'a [u8]) {
        (self.width, self.height, self.luma)
    }
}

impl fmt::Debug for DrawnPage<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DrawnPage")
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// Whether a paid picture request with an unknown outcome may be sent again without the person.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Resend {
    /// Send again within the attempt ceiling.
    Automatic,
    /// Wait for an explicit retry before sending again.
    Manual,
}

/// The built-in ink manga style written for the built-in drawing model.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Copy, Debug, Default)]
pub struct MangaInk;

impl PictureStyle for MangaInk {
    fn name(&self) -> &str {
        "manga-ink"
    }

    fn prompt(&self, scene: &Value) -> Result<String> {
        crate::generation::manga::compile_image_prompt(scene)
    }
}

/// The parts around the drawn page: who writes its scene and who judges the page.
#[derive(Clone)]
struct PageParts {
    author: Arc<dyn SceneAuthor>,
    rule: Option<Arc<dyn PageRule>>,
}

impl Default for PageParts {
    fn default() -> Self {
        Self {
            author: Arc::new(MangaStoryboard),
            rule: None,
        }
    }
}

/// Everything an application plugs in for pictures: a style, an optional gentle world, a resend rule,
/// a scene author, and a page rule.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone)]
pub struct Look {
    style: Arc<dyn PictureStyle>,
    world: Option<Arc<dyn SoftWorld>>,
    resend: Resend,
    page: PageParts,
}

impl Look {
    /// Bind a picture style, an optional gentle world, and a resend rule to the built-in scene
    /// author and page rule.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn new(
        style: Arc<dyn PictureStyle>,
        world: Option<Arc<dyn SoftWorld>>,
        resend: Resend,
    ) -> Self {
        Self {
            style,
            world,
            resend,
            page: PageParts::default(),
        }
    }

    /// Plug another scene author in place of the built-in one.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn with_author(mut self, author: Arc<dyn SceneAuthor>) -> Self {
        self.page.author = author;
        self
    }

    /// Plug another page rule in place of the built-in one.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn with_page_rule(mut self, rule: Arc<dyn PageRule>) -> Self {
        self.page.rule = Some(rule);
        self
    }

    /// Write the drawing request for a complete scene in the plugged style.
    /// Experimental embedding API; compatibility is not guaranteed.
    pub fn prompt(&self, scene: &Value) -> Result<String> {
        self.style.prompt(scene)
    }

    /// Whether a gentle world is plugged.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn gentle(&self) -> bool {
        self.world.is_some()
    }

    /// Whether an interrupted paid picture request waits for an explicit retry.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn manual(&self) -> bool {
        self.resend == Resend::Manual
    }

    /// Name the plugged parts for diagnostics and provenance.
    /// The core does not add this name to cache identities; callers include
    /// their plugged parts' revisions in the identity passed to `models::workflow`.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn name(&self) -> String {
        [
            Some(self.style.name()),
            self.world.as_ref().map(|world| world.name()),
            Some(self.page.author.name()),
            self.page.rule.as_ref().map(|rule| rule.name()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("+")
    }

    /// Let the scene author write one scene through the desk.
    pub(crate) fn draft(
        &self,
        language: &str,
        term: &str,
        sentence: &str,
        attempt: u8,
        desk: &mut dyn SceneDesk,
    ) -> VisualResult<SceneDraft> {
        self.page
            .author
            .write(language, term, sentence, attempt, desk)
    }

    /// Ask the plugged page rule, or the built-in one, what is wrong with a drawn page.
    pub(crate) fn fault(
        &self,
        scene: &Value,
        page: &DrawnPage<'_>,
        builtin: &PanelGrid,
    ) -> Option<PageFault> {
        match &self.page.rule {
            Some(rule) => rule.fault(scene, page),
            None => builtin.fault(scene, page),
        }
    }

    /// Keep the original scene request or append the plugged world's brief.
    pub(crate) fn worded(&self, mode: SceneMode, prompt: String) -> Result<String> {
        match (mode, &self.world) {
            (SceneMode::Stock, _) => Ok(prompt),
            (SceneMode::Soft, Some(world)) => Ok(format!("{prompt}\n\n{}", world.brief())),
            (SceneMode::Soft, None) => {
                bail!("a gentle retelling was requested without a plugged world")
            }
        }
    }

    /// Let the plugged world refuse a retold scene, wording it in the plugged style first.
    pub(crate) fn admit(&self, scene: &Value) -> Result<()> {
        self.admit_prompt(scene, self.style.prompt(scene)?.as_str())
    }

    /// Let the plugged world refuse a retold scene whose drawing request is already written.
    pub(crate) fn admit_prompt(&self, scene: &Value, prompt: &str) -> Result<()> {
        match &self.world {
            Some(world) => world.admit(scene, prompt),
            None => bail!("a gentle scene arrived without a plugged world"),
        }
    }

    /// Renew the picture after an explicit retry: open a new request series and leave the gentle world.
    /// Experimental embedding API; compatibility is not guaranteed.
    pub fn retry(&self, cache: &crate::generation::artifact_cache::Cache) -> Result<()> {
        crate::generation::restart_picture_request_series(cache)?;
        if self.manual() {
            crate::generation::manga::retry_image_request(
                &cache
                    .path()
                    .join(crate::generation::artifact_cache::IMAGE_ATTEMPTS_DIRECTORY),
            )?;
        }
        let soft = cache
            .path()
            .join(crate::generation::artifact_cache::SOFT_FILE);
        if soft.exists() {
            let scene = cache
                .path()
                .join(crate::generation::artifact_cache::SCENE_FILE);
            if scene.exists() {
                let value: Value = serde_json::from_slice(&std::fs::read(&scene)?)?;
                if value
                    .pointer("/manga_panel/meta/layout_selection/scene_mode")
                    .and_then(Value::as_str)
                    == Some("soft")
                {
                    std::fs::remove_file(scene)?;
                }
            }
            std::fs::remove_file(soft)?;
        }
        Ok(())
    }
}

impl Default for Look {
    fn default() -> Self {
        Self::new(Arc::new(MangaInk), None, Resend::Automatic)
    }
}

impl fmt::Debug for Look {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Look")
            .field("name", &self.name())
            .field("resend", &self.resend)
            .finish()
    }
}
