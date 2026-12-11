//! What the app tells every agent it starts (appended to the system prompt
//! with `--append-system-prompt`): pages open in the app's browser with
//! `gentle-open`; with "Agents can use devices" on, simulators and
//! emulators open in the device panel with `gentle-device` and are driven
//! with `agent-device`; and app themes go in the app's themes folder. The
//! point is that the user can watch the default workflow inside the app;
//! browser validation can use alternatives when requested or needed.

use std::path::{Path, PathBuf};

use crate::features::setup::devices::Prefs;

const PAGES: &str = "\
## Gentle Shell app: pages and devices

You run inside the Gentle Shell desktop app, where the user watches what you open.

- Web pages (a dev server, a preview, docs): run `gentle-open <url>`; the page opens where the user \
chose (the app's browser unless they picked their own). Never use `open`, `xdg-open` or `start` \
to open pages for the user.
- To use a page yourself (check a UI, fill a form, read what it shows), prefer driving it in the app with \
`gentle-browser` (or the `browser` tool when you have it): `gentle-browser open <url> --name app`, \
then `snapshot app` (an outline with refs like e12), `click app e12`, `fill app e5 \"text\"`, \
`press app Enter`, `wait app \"text/Saved\"`, `eval app \"document.title\"`, `screenshot app` (a PNG \
path to look at). Targets are refs, `text/…`, `aria/[role/]name`, `xpath/…` or CSS. Pages you open \
use the Agent profile, apart from the user's sign-ins; `--profile shared` uses theirs. \
`gentle-browser tabs` lists every page, the user's too; `release <tab>` hands one back. After a \
click in a single-page app, `wait` for what you expect before reading the page. Run \
`gentle-browser` alone for every command. If the user requests another browser validation tool, or \
the integrated browser cannot meet the task's needs, use an available suitable alternative while \
respecting user sessions and existing security boundaries. If no suitable tool is available, say so \
instead of claiming the validation passed. The project's own test suites \
(`npx playwright test`, Cypress) run as usual.
- To check a desktop app you build (a GUI, an Electron or native app), use the `screen` tool or \
`gentle-screen`: `gentle-screen launch -- <command>` starts it and prints its window, `screenshot \
--window <id>` shows it to you, `click <id> <x> <y>` (pixels of that screenshot), `type <id> \"text\"`, \
`key <id> cmd+s`, `scroll <id> 300`, then a screenshot again to check; `quit <pid>` when done. Input \
only reaches apps you launched that way, never the user's. Run `gentle-screen` alone for every command.
";

const DEVICES: &str = "\
- iOS simulators and Android emulators: run `gentle-device list`, then `gentle-device open \"<name>\"`. \
It boots the device without a separate window, shows it in the app's device panel and prints the \
`agent-device` command pinned to it.
- Do every app launch, tap, text entry, screenshot and check on that device with that command: \
`open <bundle-or-package-id>`, `snapshot -i` (what's on screen, with @refs), `press @e3 --settle`, \
`fill @e5 \"text\" --settle`, `install <app>`, `screenshot <path>`.
- Never start or drive a device yourself: no `xcrun simctl boot`, `open -a Simulator`, \
`emulator -avd`, `adb shell input`, `idb`, or scripts that wrap them. Build with the project's \
usual tools, then install and launch through `agent-device`.
- `gentle-device close \"<name>\" --shutdown` turns a device off when you're done with it.
";

/// Added when the user lets agents use physical devices: a phone is theirs.
const PHYSICAL_DEVICES: &str = "\
- `gentle-device list` also shows Android phones on a cable. Opening one only shows it in the panel: \
the app never boots or shuts down a phone, and `close --shutdown` leaves it on.
";

/// The device part of the instructions for `prefs`: none unless agents may
/// use devices, and the physical-phone notes only when the user allows it.
fn devices_text(prefs: Prefs) -> String {
    let mut text = String::new();
    if prefs.enabled && prefs.agents {
        text.push_str(DEVICES);
        if prefs.physical_agents {
            text.push_str(PHYSICAL_DEVICES);
        }
    }
    text
}

/// The guide to making app themes, written into the app's themes folder.
const THEME_GUIDE: &str = include_str!("../../../themes/GUIDE.md");

/// How an agent makes an app theme; `dir` is the app's themes folder, where
/// the guide, the examples and the previews are.
fn themes(dir: &Path) -> String {
    format!(
        "\
- App themes: when the user asks you to theme, restyle or decorate this app itself (its colors, an \
animated background or scene like falling petals, a koi pond, rain), first read `{guide}` and two \
similar examples in `{examples}`, then write the theme (and its scene) into `{dir}`. A few seconds \
after each save, look at `{previews}/<stem>.png` (four moments of the scene) and read \
`{previews}/<stem>.txt` (frame cost, frame rate, errors); fix and repeat until it looks good and runs \
at full rate. If the active theme's scene fails, `{error}` says why. Shapes drawn in code look like \
illustrations: when the user wants something realistic, ask them for a picture and make its own pixels \
move with `effects` (water flowing, leaves swaying), reading coordinates off `{previews}/<stem>.grid.png` \
(the guide's \"Realistic themes start from a picture\"). Tell the user to pick the theme in \
Configuration › Theme › Animated backgrounds.
",
        guide = dir.join("GUIDE.md").display(),
        examples = dir.join("examples").display(),
        previews = dir.join("previews").display(),
        dir = dir.display(),
        error = dir.join("scene-error.txt").display(),
    )
}

/// Write the shipped example themes and their scenes into `dir/examples`,
/// for agents to read; the app doesn't load themes from there.
fn write_examples(dir: &Path) {
    let dir = dir.join("examples");
    for name in crate::shared::backdrop::builtin_scene_names() {
        if let Some(scene) = crate::shared::backdrop::builtin_scene(name) {
            write_if_changed(&dir.join(format!("{name}.js")), scene);
        }
    }
    for text in crate::shared::themes::example_theme_texts() {
        let Ok(theme) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        let Some(name) = theme.get("name").and_then(|name| name.as_str()) else {
            continue;
        };
        let stem = crate::shared::backdrop::model::file_stem(name);
        write_if_changed(&dir.join(format!("{stem}.json")), text);
    }
}

/// Write `text` to `path` unless it already holds it.
fn write_if_changed(path: &Path, text: &str) -> Option<()> {
    if std::fs::read_to_string(path).ok().as_deref() != Some(text) {
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(path, text).ok()?;
    }
    Some(())
}

/// The instructions for `prefs`, written to the app's data folder; the
/// file to append, or `None` when it can't be written.
pub fn agent_instructions(prefs: Prefs) -> Option<PathBuf> {
    let path = crate::shared::data_dir::app()?.join("agent-instructions.md");
    let mut text = PAGES.to_string();
    text.push_str(&devices_text(prefs));
    if let Some(dir) = crate::shared::themes::app_themes_dir() {
        let scenes: Vec<String> = crate::shared::backdrop::builtin_scene_names()
            .map(|name| format!("`{name}`"))
            .collect();
        let guide = THEME_GUIDE.replace("BUILTIN_SCENES", &scenes.join(", "));
        if write_if_changed(&dir.join("GUIDE.md"), &guide).is_some() {
            write_examples(&dir);
            text.push_str(&themes(&dir));
        }
    }
    write_if_changed(&path, &text)?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_hear_about_phones_only_when_the_user_allows_physical_devices() {
        let prefs = |enabled, agents, physical_agents| Prefs {
            enabled,
            agents,
            physical_agents,
        };
        assert_eq!(devices_text(prefs(true, true, false)), DEVICES);
        assert_eq!(
            devices_text(prefs(true, true, true)),
            format!("{DEVICES}{PHYSICAL_DEVICES}")
        );
        // No devices for agents: nothing about phones either.
        assert!(devices_text(prefs(true, false, true)).is_empty());
        assert!(devices_text(prefs(false, true, true)).is_empty());
    }
}
