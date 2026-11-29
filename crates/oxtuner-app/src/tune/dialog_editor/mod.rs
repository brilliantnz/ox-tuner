//! The dialog editor: a dialog's constants as editable cards.
//!
//! Tables tune maps; dialogs tune constants: fuel load, injector size, ego
//! limits. The definition groups those constants into panels, so each panel is
//! one card and each row is one value. A definition-supplied label list becomes
//! a select, a boolean becomes a switch, a raw number or string stays an input,
//! and printed text becomes an alert banner.
//!
//! The core stays the only owner of tune values. A control reports the value it
//! wants, a scalar command carries it to the core, and the echoed snapshot
//! clears the optimistic value. The editor keeps no tune state of its own.

pub(crate) mod constant;
mod helpers;
mod render;
mod state;
mod widgets;

#[cfg(test)]
mod tests;

pub(crate) use state::DialogEditor;

#[cfg(test)]
use gpui_kit::SharedString;
#[cfg(test)]
use oxtuner_core::{DialogAction, DialogField, DialogFieldKind, DialogView, FailureCode};

#[cfg(test)]
use crate::core::CoreService;
#[cfg(test)]
use crate::notifications::{self, NotificationSeverity};

#[cfg(test)]
use helpers::{
    clamp, command_block_reason, controller_message_from_flags, edited_value,
    edited_value_with_hex, sections, switch_raw_value,
};
#[cfg(test)]
use widgets::{WidgetKind, widget_kind};
