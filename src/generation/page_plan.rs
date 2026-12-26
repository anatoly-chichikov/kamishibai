//! Reads a page plan off a scene whose author did not plan the page first.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// Stands in a plan where a planning model would explain itself.
const READ: &str = "read off the scene";

/// How one view is taken; neighbours never share it unless their author says so.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Shot<'a> {
    scale: &'a str,
    angle: &'a str,
    viewpoint: &'a str,
    framing: &'a str,
    depth: &'a str,
}

/// Plan a calm page: the views of a scene show one moment side by side, each by its own camera.
///
/// On the first attempt the main view gets the largest panel when it is the first or the last
/// one. A later attempt may make the panels equal, and the registry has no layout built around a
/// middle view.
pub(crate) fn page_plan(scene: &Value) -> Result<Value> {
    let views = scene["panels"]
        .as_array()
        .filter(|views| !views.is_empty())
        .context("a scene needs at least one view in 'panels'")?;
    let count = views.len();
    let main = main_view(views)?;
    let shots = shots(views)?;
    let shown = views.iter().map(shown).collect::<Result<Vec<_>>>()?;
    let eyes = views
        .iter()
        .map(|view| camera(view, "viewpoint_subject_id", ""))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({
        "semantic_beat_count": 1,
        "semantic_relation": "single_moment",
        "coverage_audit": [],
        "panel_count": count,
        "panel_relation": if count == 1 { "single_moment" } else { "simultaneous" },
        "panel_emphasis": match main {
            _ if count == 1 => "equal",
            0 => "dominant_start",
            last if last + 1 == count => "dominant_end",
            _ => "equal",
        },
        "decomposition_mode": match count {
            1 => "single_tableau",
            2 => "wide_detail_pair",
            _ => "context_action_detail",
        },
        "motion_vector": "still",
        "intensity": "quiet",
        "spatial_relation": "same_space",
        "transition_type": if count == 1 { "none" } else { "aspect_to_aspect" },
        "reading_direction": "left_to_right_top_to_bottom",
        "literal_anchor": shown[main],
        "camera_arc": {
            "strategy": if count == 1 { "single_view" } else { "motivated_mixed" },
            "progression": shots.iter().map(|shot| shot.scale).collect::<Vec<_>>().join(" -> "),
            "motivation": "each view shows its own thing",
            "continuity": {
                "axis_mode": "not_applicable",
                "axis": "",
                "screen_direction": "not_applicable",
                "eyeline_policy": "not_applicable"
            }
        },
        "shots": shots.iter().zip(&shown).zip(&eyes).enumerate().map(|(index, ((shot, shows), eye))| json!({
            "id": format!("s{}", index + 1),
            "semantic_beat_index": 1,
            "role": if shot.framing == "insert" { "detail" } else { "action" },
            "visible_anchor": shows,
            "source_support": READ,
            "shot_scale": shot.scale,
            "viewpoint": shot.viewpoint,
            "viewpoint_anchor": eye,
            "framing": shot.framing,
            "angle": shot.angle,
            "depth_plan": shot.depth,
            "camera_motivation": shows,
            "information_gain": shows,
            "transition_trigger": if index == 0 { "scene_open" } else { "attention_shift" }
        })).collect::<Vec<_>>(),
        "selection_logic": READ
    }))
}

/// Find the view the page is built around; only the author knows which of several it is.
fn main_view(views: &[Value]) -> Result<usize> {
    let primary = views
        .iter()
        .enumerate()
        .filter(|(_, view)| view["narrative_weight"] == "primary")
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    match primary.as_slice() {
        [main] => Ok(*main),
        [] if views.len() == 1 => Ok(0),
        several => bail!(
            "a scene of {} views has {} primary ones instead of one",
            views.len(),
            several.len()
        ),
    }
}

/// Return the one thing a view is there to show.
fn shown(view: &Value) -> Result<&str> {
    view["semantic_job"]
        .as_str()
        .filter(|job| !job.trim().is_empty())
        .context("every view of a scene needs a 'semantic_job'")
}

/// List the setups of all views, deepening one that would repeat its neighbour.
fn shots(views: &[Value]) -> Result<Vec<Shot<'_>>> {
    let mut shots = Vec::with_capacity(views.len());
    for view in views {
        let taken = shot(view, "layered")?;
        let repeated = shots.last() == Some(&taken);
        shots.push(if repeated { shot(view, "deep")? } else { taken });
    }
    Ok(shots)
}

/// Set up one view: the words of its author, or the plainest camera for everyone in it.
fn shot<'a>(view: &'a Value, depth: &'a str) -> Result<Shot<'a>> {
    let scale = camera(view, "shot_scale", "medium")?;
    let near = matches!(scale, "close" | "extreme_close");
    let framing = match view["scene"]["subjects"].as_array().map_or(0, Vec::len) {
        0 if near => "insert",
        0 => "environment",
        1 => "single",
        2 => "two_shot",
        _ => "group",
    };
    Ok(Shot {
        scale,
        angle: camera(view, "angle", "eye_level")?,
        viewpoint: camera(view, "viewpoint", "objective")?,
        framing: camera(view, "framing", framing)?,
        depth: camera(view, "depth_plan", depth)?,
    })
}

/// Return one camera word of a view, or this one when its author said nothing.
fn camera<'a>(view: &'a Value, word: &str, unsaid: &'a str) -> Result<&'a str> {
    match view["scene"]["camera"].get(word) {
        None => Ok(unsaid),
        Some(said) => said
            .as_str()
            .with_context(|| format!("the camera word '{word}' of a view must be a string")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Take every view by the same camera, with this one as the main.
    fn page(views: usize, main: usize) -> Value {
        let panels = (0..views)
            .map(|view| {
                json!({
                    "semantic_job": format!("lantern {view}"),
                    "narrative_weight": if view == main { "primary" } else { "secondary" },
                    "scene": {"camera": {"shot_scale": "wide", "angle": "low"}}
                })
            })
            .collect::<Vec<_>>();
        json!({"panels": panels})
    }

    #[test]
    fn neighbouring_views_cannot_share_one_unchanged_camera() {
        let plan = page_plan(&page(4, 3)).expect("four views must be planned");
        assert_eq!(
            [0, 1, 2, 3].map(|shot| plan["shots"][shot]["depth_plan"].clone()),
            ["layered", "deep", "layered", "deep"].map(Value::from),
            "two neighbouring views kept the same camera setup"
        );
    }

    #[test]
    fn the_main_view_cannot_lose_the_largest_panel() {
        let emphasis = [(3, 0), (3, 1), (3, 2), (1, 0)].map(|(views, main)| {
            let plan = page_plan(&page(views, main)).expect("a page must be planned");
            (
                plan["panel_emphasis"].clone(),
                plan["literal_anchor"].clone(),
            )
        });
        assert_eq!(
            emphasis,
            [
                ("dominant_start", "lantern 0"),
                ("equal", "lantern 1"),
                ("dominant_end", "lantern 2"),
                ("equal", "lantern 0"),
            ]
            .map(|(curve, shows)| (Value::from(curve), Value::from(shows))),
            "the page is built around another view than its author chose"
        );
    }

    #[test]
    fn the_camera_of_an_author_cannot_be_swapped_for_another() {
        let mut scene = page(1, 0);
        let own = json!({
            "shot_scale": "close", "angle": "dutch", "viewpoint": "point_of_view",
            "viewpoint_subject_id": "skipper", "framing": "cutaway", "depth_plan": "flat"
        });
        scene["panels"][0]["scene"]["camera"] = own.clone();
        let plan = page_plan(&scene).expect("a page with its own camera must be planned");
        let shot = &plan["shots"][0];
        assert_eq!(
            json!({
                "shot_scale": shot["shot_scale"], "angle": shot["angle"],
                "viewpoint": shot["viewpoint"], "viewpoint_subject_id": shot["viewpoint_anchor"],
                "framing": shot["framing"], "depth_plan": shot["depth_plan"]
            }),
            own,
            "the plan takes a view by another camera than its author asked for"
        );
    }
}
