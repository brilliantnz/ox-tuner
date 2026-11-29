//! The pages of the Settings window.

use super::*;

pub(super) fn pages() -> Vec<SettingPage> {
    vec![
        appearance_page(),
        editor_page(),
        project_page(),
        shortcuts_page(),
        safety_page(),
        logging_page(),
        about_page(),
    ]
}

fn appearance_page() -> SettingPage {
    SettingPage::new(t!("app.settings.page.appearance"))
        .icon(IconName::Settings2)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.page.appearance"))
                .item(
                    SettingItem::new(
                        t!("app.settings.item.mode"),
                        SettingField::dropdown(
                            theme_options(),
                            |cx| cx.global::<AppSettings>().settings().ui.theme.key().into(),
                            |value, cx| {
                                AppSettings::set_theme(
                                    cx,
                                    ThemePreference::from_key(value.as_ref()),
                                );
                            },
                        ),
                    )
                    .description(t!("app.settings.theme_description").to_string())
                    .keywords(["theme", "appearance", "dark", "light"]),
                )
                .item(
                    SettingItem::new(
                        t!("app.settings.item.language"),
                        SettingField::dropdown(
                            language_options(),
                            |cx| {
                                cx.global::<AppSettings>()
                                    .settings()
                                    .ui
                                    .language
                                    .clone()
                                    .into()
                            },
                            |value, cx| AppSettings::set_language(cx, value.as_ref()),
                        ),
                    )
                    .keywords(["language", "locale", "translation"]),
                ),
        )
}

/// Dropdown options as `(value, label)`.
///
/// gpui-kit's dropdown stores the first element of the pair and shows the
/// second. Building them the other way round made every pick read back as an
/// unknown key, so the theme silently stayed on its default.
pub(crate) fn theme_options() -> Vec<(SharedString, SharedString)> {
    [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ]
    .into_iter()
    .map(|preference| (preference.key().into(), preference.label().into()))
    .collect()
}

/// Languages the build ships, as `(code, label)`.
///
/// A language's label is written in that language and stays the same across
/// locales, so the label comes from the locale file's `app.language.<code>`
/// key rather than the active locale.
fn language_options() -> Vec<(SharedString, SharedString)> {
    vec![(preferences::DEFAULT_LANGUAGE.into(), t!("app.language.en"))]
}

/// The table editor's display preferences.
fn editor_page() -> SettingPage {
    SettingPage::new(t!("app.settings.page.editor"))
        .icon(IconName::Columns3Cog)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.group.table"))
                .item(
                    SettingItem::new(
                        t!("app.settings.item.header_wash_for_ranges"),
                        SettingField::switch(
                            |cx| {
                                cx.global::<AppSettings>()
                                    .settings()
                                    .ui
                                    .table_header_wash_for_ranges
                            },
                            |value, cx| {
                                AppSettings::set_table_header_wash_for_ranges(cx, value);
                            },
                        ),
                    )
                    .description(t!("app.settings.header_wash_for_ranges_description").to_string())
                    .keywords([
                        "table",
                        "header",
                        "bin",
                        "range",
                        "selection",
                        "highlight",
                    ]),
                ),
        )
}

fn project_page() -> SettingPage {
    SettingPage::new(t!("app.settings.page.project"))
        .icon(IconName::Folder)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.group.startup"))
                .item(
                    SettingItem::new(
                        t!("app.settings.item.auto_reopen"),
                        SettingField::switch(
                            |cx| cx.global::<AppSettings>().settings().project.auto_reopen,
                            |value, cx| AppSettings::set_auto_reopen(cx, value),
                        ),
                    )
                    .description(t!("app.settings.auto_reopen_description").to_string())
                    .keywords(["project", "reopen", "startup", "recent"]),
                ),
        )
}

/// Keyboard shortcuts, from the static table that also binds them.
///
/// Reading [`SHORTCUTS`] rather than the live keymap means the page cannot show
/// a binding the app does not use: the table *is* what `app::bindings` binds,
/// and a unit test checks that no two entries share a key.
fn shortcuts_page() -> SettingPage {
    let items: Vec<SettingItem> = SHORTCUTS.iter().map(shortcut_item).collect();

    SettingPage::new(t!("app.settings.page.shortcuts"))
        .icon(IconName::SquareTerminal)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.page.shortcuts"))
                .items(items),
        )
}

/// One read-only shortcut row: the command's name and its keys.
fn shortcut_item(shortcut: &'static Shortcut) -> SettingItem {
    SettingItem::new(
        shortcut.title(),
        SettingField::render(move |_, _, _| match Keystroke::parse(shortcut.keys()) {
            Ok(keystroke) => h_flex().child(Kbd::new(keystroke)).into_any_element(),
            // Unbound: say so rather than render an empty row slot.
            Err(_) => div().child("—").into_any_element(),
        }),
    )
}

fn safety_page() -> SettingPage {
    SettingPage::new(t!("app.settings.page.safety"))
        .icon(IconName::CircleAlert)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.group.guardrails"))
                .item(
                    SettingItem::render(|options, _, cx| {
                        let accepted = cx
                            .global::<AppSettings>()
                            .settings()
                            .safety
                            .disclaimer_accepted;
                        let muted = cx.theme().muted_foreground;

                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(t!("app.settings.item.safety_disclaimer"))
                                    .child(div().text_sm().text_color(muted).child(if accepted {
                                        t!("app.settings.disclaimer_accepted")
                                    } else {
                                        t!("app.settings.disclaimer_not_accepted")
                                    })),
                            )
                            .child(
                                Button::new("review-disclaimer")
                                    .label(t!("app.settings.review"))
                                    .outline()
                                    .with_size(options.size())
                                    .on_click(|_, window, cx| crate::disclaimer::show(window, cx)),
                            )
                            .into_any_element()
                    })
                    .keywords(["disclaimer", "safety", "warning"]),
                ),
        )
}

fn logging_page() -> SettingPage {
    SettingPage::new(t!("app.settings.page.logging"))
        .icon(IconName::SquareText)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.group.diagnostics"))
                .item(
                    SettingItem::new(
                        t!("app.settings.item.verbose_logging"),
                        SettingField::switch(
                            |cx| cx.global::<AppSettings>().settings().logging.verbose,
                            |value, cx| AppSettings::set_log_verbose(cx, value),
                        ),
                    )
                    .description(t!("app.settings.verbose_logging_description").to_string())
                    .keywords([
                        "log",
                        "logging",
                        "debug",
                        "verbose",
                        "diagnostics",
                        "tracing",
                    ]),
                )
                .item(
                    SettingItem::new(
                        t!("app.settings.item.log_file"),
                        SettingField::render(|_, _, cx| {
                            let text = match crate::platform::logging::handle(cx) {
                                Some(handle) => handle.path().map_or_else(
                                    || t!("app.settings.log_file_console_only").to_string(),
                                    |path| path.display().to_string(),
                                ),
                                None => t!("app.settings.log_file_unavailable").to_string(),
                            };

                            div().text_sm().child(text)
                        }),
                    )
                    .keywords(["log", "file", "path"]),
                ),
        )
}

fn about_page() -> SettingPage {
    SettingPage::new(t!("app.settings.page.about"))
        .icon(IconName::Info)
        .group(
            SettingGroup::new()
                .title(t!("app.settings.group.application"))
                .items(vec![
                    SettingItem::new(
                        t!("app.settings.item.version"),
                        SettingField::render(|_, _, _| {
                            div().child(concat!("v", env!("CARGO_PKG_VERSION")))
                        }),
                    ),
                    SettingItem::new(
                        t!("app.settings.item.license"),
                        SettingField::render(|_, _, _| div().child("GPL-3.0-or-later")),
                    ),
                    SettingItem::new(
                        t!("app.settings.item.source_code"),
                        SettingField::render(|options, _, _| {
                            Button::new("open-homepage")
                                .label(t!("app.settings.github_label"))
                                .ghost()
                                .with_size(options.size())
                                .on_click(|_, _, cx| {
                                    cx.open_url("https://github.com/brilliantnz/ox-tuner");
                                })
                        }),
                    ),
                ]),
        )
}
