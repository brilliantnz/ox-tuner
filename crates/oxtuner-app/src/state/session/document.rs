//! The persisted session document and its schema.

use std::path::{Path, PathBuf};

use gpui_kit::{App, Bounds, Global, Pixels, point, px, size};
use oxtuner_core::ProjectLayout;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{maximize_shaped, overlap_area};
use crate::constants::{MAIN_WINDOW_MIN_HEIGHT, MAIN_WINDOW_MIN_WIDTH};
use crate::platform::paths::AppPaths;
use crate::state::store;

/// The on-disk shape this build writes.
///
/// The app is experimental, so a shape change deletes the stale file and lets
/// it be written again; no migration is needed. The number stays at its initial
/// value and only guards against a file from a newer build being half-read.
pub(crate) const STATE_SCHEMA_VERSION: u32 = 1;

/// Width limits of the primary (navigation) sidebar.
pub(crate) const PRIMARY_SIDEBAR_WIDTH_RANGE: std::ops::Range<f32> = 180.0..420.0;
/// Width limits of the secondary (inspector) sidebar.
pub(crate) const SECONDARY_SIDEBAR_WIDTH_RANGE: std::ops::Range<f32> = 200.0..480.0;
/// Height limits of the bottom panel.
pub(crate) const BOTTOM_PANEL_HEIGHT_RANGE: std::ops::Range<f32> = 180.0..480.0;

/// The JSON document at `<config>/state.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppStateData {
    pub(crate) schema_version: u32,
    pub(crate) window: WindowState,
    pub(crate) layout: LayoutState,
    pub(crate) last_project: Option<PathBuf>,
}

impl Default for AppStateData {
    fn default() -> Self {
        Self {
            schema_version: STATE_SCHEMA_VERSION,
            window: WindowState::default(),
            layout: LayoutState::default(),
            last_project: None,
        }
    }
}

impl AppStateData {
    pub(super) fn from_json_value(mut value: Value) -> Result<Self, String> {
        let version = value
            .get("schema_version")
            .and_then(Value::as_u64)
            .map_or(0, |version| u32::try_from(version).unwrap_or(u32::MAX));

        match version {
            STATE_SCHEMA_VERSION | 0 => {
                // A file written before the field existed picks the current
                // default through serde; nothing needs rewriting here.
            }
            version if version < STATE_SCHEMA_VERSION => {
                return Err(format!(
                    "state schema {version} is older than the supported range"
                ));
            }
            version => {
                return Err(format!(
                    "state schema {version} is newer than this build supports ({STATE_SCHEMA_VERSION})"
                ));
            }
        }

        if let Some(object) = value.as_object_mut() {
            object.insert("schema_version".into(), STATE_SCHEMA_VERSION.into());
        }

        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    /// The active project folder, if one has been chosen.
    pub(crate) fn last_project(&self) -> Option<&Path> {
        self.last_project.as_deref()
    }
}

/// Window geometry.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct WindowState {
    /// The last non-maximized bounds, so un-maximizing restores a useful size.
    pub(crate) bounds: Option<WindowRect>,
    pub(crate) maximized: bool,
}

impl WindowState {
    /// Whether the stored rectangle is a **maximize-shaped** frame recorded as
    /// windowed geometry.
    ///
    /// Such a rectangle is never usable: creating the window at it and then
    /// zooming does not enlarge it, and the next zoom step produces a slightly
    /// smaller frame, so the window ratchets down launch after launch. It is
    /// cleared on start-up so the file heals as well as the window.
    ///
    /// A display too small for the minimum window has no windowed frame that is
    /// not display-sized, so geometry cannot tell a maximize from the designed
    /// size there; nothing is healed in that case.
    pub(crate) fn bounds_are_maximize_shaped(&self, cx: &App) -> bool {
        let Some(stored) = self.bounds.map(WindowRect::to_bounds) else {
            return false;
        };
        let designed = Self::default_bounds(cx);

        cx.displays()
            .iter()
            .any(|display| maximize_shaped(&display.visible_bounds(), &stored, &designed))
    }

    /// The geometry the window takes while it is **windowed**.
    ///
    /// This is the size the window is created with, and the size zooming out
    /// returns to, so it must be a size a person could work in — never one of the
    /// maximize-shaped frames [`Self::bounds_are_maximize_shaped`] rejects, which
    /// would be replaced by [`Self::default_bounds`]. On a display smaller than
    /// the minimum, [`Self::default_bounds`] is itself larger than the visible
    /// area; the platform keeps it at the minimum and the extra room is simply
    /// off screen.
    ///
    /// A rectangle whose display is gone (the monitor was unplugged) is kept but
    /// re-centred on the current one.
    pub(crate) fn windowed_bounds(&self, cx: &App) -> Bounds<Pixels> {
        if self.bounds_are_maximize_shaped(cx) {
            return Self::default_bounds(cx);
        }

        let Some(stored) = self.bounds.map(WindowRect::to_bounds) else {
            return Self::default_bounds(cx);
        };

        let on_a_display = cx
            .displays()
            .iter()
            .any(|display| overlap_area(&display.visible_bounds(), &stored) > 0.);
        if on_a_display {
            stored
        } else {
            Bounds::centered(None, stored.size, cx)
        }
    }

    /// The designed first-run size: the main window's minimum size, centred.
    ///
    /// It matches `window_min_size` in the window options on purpose. A smaller
    /// default is a size the platform refuses to keep, so the window would be
    /// grown on the first frame and the restored geometry would disagree with
    /// what the user sees.
    pub(crate) fn default_bounds(cx: &App) -> Bounds<Pixels> {
        let designed = size(px(MAIN_WINDOW_MIN_WIDTH), px(MAIN_WINDOW_MIN_HEIGHT));
        let half = size(
            px(MAIN_WINDOW_MIN_WIDTH / 2.),
            px(MAIN_WINDOW_MIN_HEIGHT / 2.),
        );

        // Centre the designed size itself: `Bounds::centered` clamps the size to
        // the display first, and the platform's minimum wins over that clamp.
        // On a display larger than the minimum both give the same rectangle; on
        // a smaller one the window still overflows evenly instead of only to
        // the bottom-right.
        let origin = cx
            .primary_display()
            .map(|display| display.visible_bounds().center())
            .map_or_else(
                || point(px(0.), px(0.)),
                |center| point(center.x - half.width, center.y - half.height),
            );

        Bounds::new(origin, designed)
    }
}

/// A window rectangle in device-independent pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct WindowRect {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl WindowRect {
    pub(crate) fn from_bounds(bounds: &Bounds<Pixels>) -> Self {
        Self {
            x: bounds.origin.x.as_f32(),
            y: bounds.origin.y.as_f32(),
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
        }
    }

    pub(crate) fn to_bounds(self) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.x), px(self.y)),
            size(px(self.width.max(640.)), px(self.height.max(480.))),
        )
    }
}

/// Sizes and visibility of the three main shell view panels, in pixels.
///
/// The panels are independent: any of them can be hidden, and the editor
/// absorbs whatever space is left.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each panel visibility is an independent layout fact"
)]
pub(crate) struct LayoutState {
    pub(crate) primary_sidebar_width: f32,
    pub(crate) secondary_sidebar_width: f32,
    pub(crate) bottom_panel_height: f32,
    /// Whether the navigation sidebar is open.
    #[serde(default = "default_true")]
    pub(crate) primary_sidebar_visible: bool,
    /// Whether the inspector sidebar is open.
    #[serde(default = "default_true")]
    pub(crate) secondary_sidebar_visible: bool,
    /// Whether the output panel is open. Missing in older files, where it did
    /// not exist; `serde(default)` on a struct field would use `false`, so the
    /// default is named explicitly.
    #[serde(default = "default_true")]
    pub(crate) bottom_panel_visible: bool,
    /// Whether the table grid draws its Y axis downward: low bins at the top.
    ///
    /// The default draws it upward like a chart, so the low bin is at the
    /// bottom and the column header sits under the table, the way a
    /// reference editor opens a table.
    ///
    /// This one is **not** stored in `state.json`: how a table is drawn belongs
    /// to the project whose table it is, so it lives in the project's own
    /// `project.json` and is echoed here only while that project is open. A
    /// standalone definition has no state file, so it starts from the default.
    #[serde(skip)]
    pub(crate) table_low_at_top: bool,
}

pub(crate) const fn default_true() -> bool {
    true
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            primary_sidebar_width: ProjectLayout::DEFAULT_PRIMARY_SIDEBAR_WIDTH,
            secondary_sidebar_width: ProjectLayout::DEFAULT_SECONDARY_SIDEBAR_WIDTH,
            bottom_panel_height: ProjectLayout::DEFAULT_BOTTOM_PANEL_HEIGHT,
            primary_sidebar_visible: true,
            secondary_sidebar_visible: true,
            bottom_panel_visible: true,
            table_low_at_top: false,
        }
    }
}

impl LayoutState {
    pub(crate) fn primary_sidebar(&self) -> Pixels {
        px(clamp(
            self.primary_sidebar_width,
            PRIMARY_SIDEBAR_WIDTH_RANGE,
        ))
    }

    pub(crate) fn secondary_sidebar(&self) -> Pixels {
        px(clamp(
            self.secondary_sidebar_width,
            SECONDARY_SIDEBAR_WIDTH_RANGE,
        ))
    }

    pub(crate) fn bottom_panel(&self) -> Pixels {
        px(clamp(self.bottom_panel_height, BOTTOM_PANEL_HEIGHT_RANGE))
    }

    /// The project state this layout is stored as.
    pub(crate) fn to_project_layout(&self) -> ProjectLayout {
        ProjectLayout {
            primary_sidebar_width: self.primary_sidebar_width,
            secondary_sidebar_width: self.secondary_sidebar_width,
            bottom_panel_height: self.bottom_panel_height,
            primary_sidebar_visible: self.primary_sidebar_visible,
            secondary_sidebar_visible: self.secondary_sidebar_visible,
            bottom_panel_visible: self.bottom_panel_visible,
            table_low_at_top: self.table_low_at_top,
        }
    }

    /// Takes the panel layout a project stored.
    ///
    /// The stored numbers are used as they are: [`Self::primary_sidebar`] and
    /// the other readers clamp them, so a file edited by hand cannot open a
    /// panel at an unusable size.
    pub(crate) fn apply_project_layout(&mut self, layout: &ProjectLayout) {
        self.primary_sidebar_width = layout.primary_sidebar_width;
        self.secondary_sidebar_width = layout.secondary_sidebar_width;
        self.bottom_panel_height = layout.bottom_panel_height;
        self.primary_sidebar_visible = layout.primary_sidebar_visible;
        self.secondary_sidebar_visible = layout.secondary_sidebar_visible;
        self.bottom_panel_visible = layout.bottom_panel_visible;
        self.table_low_at_top = layout.table_low_at_top;
    }

    /// Records the width the outer group reports for its first panel: the
    /// primary sidebar.
    ///
    /// Short slices are ignored rather than indexed: the group reports whatever
    /// panels it currently holds, and a panel can be hidden.
    pub(crate) fn apply_primary_sidebar(&mut self, sizes: &[Pixels]) {
        if let Some(width) = sizes.first() {
            self.primary_sidebar_width = width.as_f32();
        }
    }

    /// Records the width the panel group reports for its second panel: the
    /// secondary sidebar.
    pub(crate) fn apply_secondary_sidebar(&mut self, sizes: &[Pixels]) {
        if let Some(width) = sizes.get(1) {
            self.secondary_sidebar_width = width.as_f32();
        }
    }

    /// Records the height the editor group reports for its second panel: the
    /// bottom panel.
    pub(crate) fn apply_bottom_panel(&mut self, sizes: &[Pixels]) {
        if let Some(height) = sizes.get(1) {
            self.bottom_panel_height = height.as_f32();
        }
    }
}

pub(crate) fn clamp(value: f32, range: std::ops::Range<f32>) -> f32 {
    value.clamp(range.start, range.end)
}

/// The parsed session document plus the file it came from.
#[derive(Debug)]
pub struct AppState {
    pub(super) path: PathBuf,
    pub(super) data: AppStateData,
}

impl Global for AppState {}

impl AppState {
    /// Loads `<config>/state.json`, or starts from defaults when it is missing
    /// or unreadable. An unreadable file is moved aside before defaults replace
    /// it.
    pub fn load(paths: &AppPaths) -> Self {
        let path = paths.state_file();
        let data = match store::read_json::<Value>(&path) {
            Ok(Some(value)) => match AppStateData::from_json_value(value) {
                Ok(data) => data,
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "state file is invalid");
                    if let Err(move_error) = store::quarantine(&path) {
                        tracing::warn!(error = %move_error, "could not move invalid state aside");
                    }
                    AppStateData::default()
                }
            },
            Ok(None) => AppStateData::default(),
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "could not read state");
                if let Err(move_error) = store::quarantine(&path) {
                    tracing::warn!(error = %move_error, "could not move invalid state aside");
                }
                AppStateData::default()
            }
        };

        Self { path, data }
    }

    pub(crate) fn session_document(&self) -> &AppStateData {
        &self.data
    }

    pub(crate) fn last_project(&self) -> Option<&Path> {
        self.data.last_project()
    }

    /// Writes the current document synchronously (project opened, app quitting).
    ///
    /// A debounced write already in flight may rename after this one and leave
    /// an older snapshot behind. That is acceptable: the state file is a
    /// convenience, and a lost window position costs one restore.
    pub(crate) fn save(cx: &App) {
        let global = cx.global::<AppState>();
        if let Err(error) = store::write_json(&global.path, &global.data) {
            tracing::error!(
                %error,
                path = %global.path.display(),
                "could not save application state"
            );
        }
    }

    /// Mutates the session document. The caller decides when to persist.
    pub(crate) fn update_global(cx: &mut App, edit_document: impl FnOnce(&mut AppStateData)) {
        let global = cx.global_mut::<Self>();
        edit_document(&mut global.data);
        global.data.schema_version = STATE_SCHEMA_VERSION;
    }

    /// Replaces the in-memory document and path; used by tests.
    #[cfg(test)]
    pub(super) fn with(data: AppStateData) -> Self {
        Self {
            path: PathBuf::from("/tmp/oxtuner-state.json"),
            data,
        }
    }
}
