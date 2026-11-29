//! The table editor: toolbar, the table widget, and the line under them.
//!
//! This view owns the relationship between the table and the core. The table
//! asks for edits; this sends them as commands and feeds the echoed snapshot
//! back. The Y-axis flip is a workspace view preference, persisted with the
//! panel layout so it survives a restart.

mod helpers;
mod render;
mod state;

#[cfg(test)]
mod tests;

use std::{collections::HashMap, path::PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::separator::Separator;
use gpui_kit::component::toolbar::Toolbar;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window, div, px,
};
use oxtuner_core::{Failure, FailureCode, SaveReport, TableView};
use oxtuner_ui::curve::{Curve, CurveEvent, CurveSnapshot};
use oxtuner_ui::table::{BulkOp, CellPos, GridAction, Table, TableEvent};

use crate::core::{CoreService, edit_table, read_table};
use crate::i18n::t;
use crate::settings::preferences::AppSettings;
use crate::state::session::{AppState, schedule_save};

pub(crate) use helpers::{bulk_item, format_value, rebin_item};
pub(crate) use state::TableEditor;
