# oxtuner-app

The native application shell and the `oxtuner` executable.

The binary in `src/main.rs` bootstraps the process. The library in `src/lib.rs`
owns GPUI initialization, application state, window layout, views, and the
adapters that connect those views to the headless `oxtuner-core` crate.

## Runtime flow

```mermaid
flowchart LR
    main[src/main.rs] --> init[settings, paths, logging, theme]
    init --> core[oxtuner-core service]
    init --> window[main window]
    window --> views[shell, workspace, feature views]
    views -->|typed commands| core
    core -->|events and snapshots| views
    core -->|latest frame and history| realtime[realtime views]
```

The application starts logging before reading settings and session state,
installs globals before opening a window, and starts the core before reopening
the last project. The optional `--sim` argument connects the simulator after a
definition is loaded; `--log-file` requests file logging.

The New Project wizard has two sources. Auto-detect creates from the
controller's tune: the core verifies the signature, reads every page and seeds
the project from that image. A manually picked `.ini` creates from the
definition's defaults. A failed ECU read fails the create instead of silently
switching sources.

## Where to start

- `src/main.rs` — process bootstrap and command-line flags.
- `src/app/` — app-level wiring: actions, bindings, menus, modal policy and the
  main window.
- `src/shell/` and `src/workspace/` — main-window chrome, panels, the dock and
  its tabs.
- `src/core/` — owns the core handle and thread, folds core events into
  renderable status, and wakes views when realtime data changes.
- `src/project/`, `src/connection/`, `src/write_safety/`, `src/wizard/`,
  `src/tune/` and `src/realtime/` — features grouped by capability.
- `src/settings/`, `src/state/`, and `src/platform/` — preferences, persisted
  session state, and platform-specific paths and logging.
- `src/theme.rs`, `src/i18n.rs` and `src/notifications/` — theme, localization
  and notifications; domain-agnostic presentation helpers live in `oxtuner-ui`.

When changing a view, follow its command into `src/core/` rather than adding
application state to the widget. The UI sends commands through `CoreHandle`;
the core owns the definition, tune, and ECU conversation. Realtime frames use
a separate bounded data path.

For a hardware-free run:

```sh
cargo run -p oxtuner-app -- --sim
```

Tests: `cargo nextest run -p oxtuner-app`. The view tests use gpui-kit's
headless test support; this crate has no benchmark target because its
application views require a window.
