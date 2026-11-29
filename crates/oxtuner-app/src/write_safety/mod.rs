//! Destructive ECU operations: confirmations, the write journal and snapshots.
//!
//! Every dialog here names the object and the verb, states what will happen and
//! offers one explicit commit button. Safety policy still lives in the core
//! (ADR-0011); these dialogs only ask for the intent the core requires.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, FontWeight, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window, div, px,
};

use crate::app::dialog;
use crate::core::{self, CoreService};
use crate::i18n::t;

pub(crate) mod burn;
pub(crate) mod conflicts;
pub(crate) mod enable_writes;
pub(crate) mod import;
pub(crate) mod import_consent;
pub(crate) mod journal;
pub(crate) mod revert;
pub(crate) mod review;
pub(crate) mod safety;
pub(crate) mod snapshots;
pub(crate) mod write;

pub(crate) use burn::show_burn;
pub(crate) use conflicts::{retry_pending_review, show_conflicts};
pub(crate) use enable_writes::show_enable_writes;
pub(crate) use import::choose_import;
pub(crate) use import_consent::show_import_consent;
pub(crate) use journal::show_journal;
pub(crate) use revert::show_revert;
pub(crate) use safety::safety_warnings;
pub(crate) use snapshots::show_snapshots;
pub(crate) use write::show_write;
