//! The built-in page rule: a drawn page keeps the panel grid its scene was laid out on.

use image::GrayImage;
use serde_json::Value;

use super::BorderDetector;
use super::render::{
    TOPOLOGY_PENALTY, has_active_layout, registry_topology_matches, requires_gutter,
    topology_penalty,
};
use crate::models::{DrawnPage, PageFault, PageRule};

/// Asks for every planned panel in its place, apart from its neighbours.
///
/// Plugged by default beside [`MangaInk`](crate::models::MangaInk) and
/// [`MangaStoryboard`](crate::models::MangaStoryboard). A figure that steps out of its panel on
/// purpose excuses the page.
/// Experimental embedding API; compatibility is not guaranteed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PanelGrid {
    border: BorderDetector,
}

impl PanelGrid {
    /// Measure pages with this border detector.
    /// Experimental embedding API; compatibility is not guaranteed.
    #[must_use]
    pub fn new(border: BorderDetector) -> Self {
        Self { border }
    }

    /// Weigh how far a drawing is from the grid of its scene.
    fn deviation(&self, scene: &Value, drawing: &GrayImage) -> Option<(u32, String)> {
        let panels = scene
            .pointer("/manga_panel/panels")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if has_active_layout(scene) {
            return (!registry_topology_matches(&self.border, scene, drawing, panels))
                .then(|| topology_penalty(&self.border, scene, drawing, panels));
        }
        (requires_gutter(scene, panels) && !self.border.gutter(drawing)).then(|| {
            (
                TOPOLOGY_PENALTY,
                String::from("no white gutter separates the panels"),
            )
        })
    }
}

impl PageRule for PanelGrid {
    fn name(&self) -> &str {
        "panel-grid"
    }

    fn fault(&self, scene: &Value, page: &DrawnPage<'_>) -> Option<PageFault> {
        let (width, height, luma) = page.into_parts();
        let drawn = GrayImage::from_raw(width, height, luma.to_vec())
            .expect("invariant: a drawn page has one brightness value per pixel");
        let levelled = if self.border.borders(&drawn).is_empty() {
            drawn
        } else {
            self.border.repaired(&drawn)
        };
        self.deviation(scene, &levelled)
            .map(|(weight, finding)| PageFault::new(weight, finding).excused_by_breakout())
    }
}
