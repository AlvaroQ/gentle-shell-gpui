//! Devices: the two switches (Use devices, Agents can use devices) and what
//! they need from this machine. Turning one on installs its package (the
//! device hub, agent-device) into the app's folder; the work itself is
//! `setup::devices`, the panel and the hub are `features::devices`.

use crate::shared::button::ActionButton;
use gpui_kit::assets::IconName;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::layout::{self, Tone, actions, note, section_described, setting, status_row};
use super::{SettingsEvent, SettingsView};
use crate::features::onboarding::OnboardingEvent;
use crate::features::setup::Words;
use crate::features::setup::devices::{self as setup, DevicesStatus, Prefs};
use crate::shared::{language, ui};

/// Install output lines kept on screen.
const LOG_KEEP: usize = 8;

#[derive(Default)]
pub(super) struct Devices {
    status: Option<DevicesStatus>,
    prefs: Prefs,
    job: Option<String>,
    log: Vec<String>,
    note: Option<(String, bool)>,
    task: Option<Task<()>>,
}

/// An install, run on the background executor.
type Work = fn(&(dyn Fn(String) + Send + Sync), &Words) -> Result<(), String>;

/// Which switch a change is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Switch {
    Use,
    Agents,
    /// Agents may also use physical devices; installs nothing.
    PhysicalAgents,
}

impl SettingsView {
    pub(super) fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        self.devices.prefs = setup::prefs();
        self.devices.task = Some(cx.spawn(async move |this, cx| {
            let status = cx
                .background_executor()
                .spawn(async { setup::status() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.devices.status = Some(status);
                cx.notify();
            });
        }));
    }

    /// Flip a switch. Turning one on installs what it needs first; it stays
    /// off when that fails.
    fn set_device_switch(&mut self, switch: Switch, on: bool, cx: &mut Context<Self>) {
        if self.devices.job.is_some() {
            return;
        }
        let mut prefs = self.devices.prefs;
        match switch {
            Switch::Use => prefs.enabled = on,
            Switch::Agents => prefs.agents = on,
            Switch::PhysicalAgents => prefs.physical_agents = on,
        }
        // Letting agents use connected devices installs nothing.
        if !on || switch == Switch::PhysicalAgents {
            self.save_device_prefs(prefs, cx);
            return;
        }
        let (label, work): (String, Work) = match switch {
            Switch::Use => (
                language::text(cx, "settings.devices.installing_hub"),
                setup::install_hub,
            ),
            Switch::Agents => (
                language::text(cx, "settings.devices.installing_agent"),
                setup::install_agent,
            ),
            Switch::PhysicalAgents => return,
        };
        self.devices.job = Some(label);
        self.devices.log.clear();
        self.devices.note = None;
        let (tx, rx) = async_channel::unbounded::<String>();
        let words = Words::read(cx);
        self.devices.task = Some(cx.spawn(async move |this, cx| {
            let done = cx.background_executor().spawn(async move {
                let log = move |line: String| {
                    let _ = tx.send_blocking(line);
                };
                work(&log, &words)
            });
            while let Ok(line) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    this.devices.log.push(line);
                    let extra = this.devices.log.len().saturating_sub(LOG_KEEP);
                    this.devices.log.drain(..extra);
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let result = done.await;
            let status = cx
                .background_executor()
                .spawn(async { setup::status() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.devices.job = None;
                this.devices.status = Some(status);
                match result {
                    Ok(()) => {
                        this.devices.log.clear();
                        this.save_device_prefs(prefs, cx);
                    }
                    Err(error) => this.devices.note = Some((error, false)),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_device_prefs(&mut self, prefs: Prefs, cx: &mut Context<Self>) {
        match setup::save_prefs(prefs) {
            Ok(()) => {
                let agents_changed = prefs.agents != self.devices.prefs.agents;
                self.devices.prefs = prefs;
                self.devices.note = agents_changed
                    .then(|| (language::text(cx, "settings.devices.agents_note"), true));
                cx.emit(SettingsEvent::DevicesChanged(prefs));
            }
            Err(error) => self.devices.note = Some((error, false)),
        }
        cx.notify();
    }

    fn device_switch(
        &self,
        id: &'static str,
        label: String,
        hint: String,
        switch: Switch,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        setting(
            label,
            Some(hint.into()),
            layout::switch(
                id,
                on,
                cx.listener(move |this, on: &bool, _, cx| this.set_device_switch(switch, *on, cx)),
            ),
        )
    }

    pub(super) fn devices_section(&self, cx: &mut Context<Self>) -> Div {
        let section = section_described(
            IconName::Smartphone,
            language::text(cx, "settings.devices.section"),
            language::text(cx, "settings.devices.description"),
        );
        let Some(status) = &self.devices.status else {
            return section.child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(ui::muted())
                    .child(Spinner::new().xsmall().color(ui::accent()))
                    .child(language::text(cx, "settings.devices.looking")),
            );
        };
        let prefs = self.devices.prefs;
        let installs_when_on = language::text(cx, "settings.devices.installs_when_on");
        let installed = |found: bool, package: &setup::Package| {
            if found {
                format!("{} {}", package.name, package.version)
            } else {
                format!("{} {} ({installs_when_on})", package.name, package.version)
            }
        };
        let node = match &status.node {
            Some((_, (a, b, c))) if status.node_ok() => format!("Node.js {a}.{b}.{c}"),
            Some((_, (a, b, c))) => format!(
                "Node.js {a}.{b}.{c}: {}",
                language::text(cx, "settings.devices.node_too_old")
            ),
            None => language::text(cx, "settings.devices.node_missing"),
        };
        let ios = match &status.ios {
            Ok(()) => language::text(cx, "settings.devices.ios_ready"),
            Err(why) => language::text(cx, why.text_key()),
        };
        let android = match &status.android_sdk {
            Some(sdk) => sdk.display().to_string(),
            None => language::text(cx, "settings.devices.android_missing"),
        };
        let ffmpeg_missing = status.ffmpeg.is_none() && status.android_sdk.is_some();
        let met = |ok: bool| if ok { Tone::Success } else { Tone::Warning };
        section
            .child(self.device_switch(
                "devices-use",
                language::text(cx, "settings.devices.use"),
                format!(
                    "{} {}",
                    language::text(cx, "settings.devices.use_hint"),
                    installed(status.hub.is_some(), &setup::HUB)
                ),
                Switch::Use,
                prefs.enabled,
                cx,
            ))
            .child(self.device_switch(
                "devices-agents",
                language::text(cx, "settings.devices.agents"),
                format!(
                    "{} {}",
                    language::text(cx, "settings.devices.agents_hint"),
                    installed(status.agent.is_some(), &setup::AGENT)
                ),
                Switch::Agents,
                prefs.agents,
                cx,
            ))
            .child(self.device_switch(
                "devices-physical-agents",
                language::text(cx, "settings.devices.physical_agents"),
                language::text(cx, "settings.devices.physical_agents_hint"),
                Switch::PhysicalAgents,
                prefs.physical_agents,
                cx,
            ))
            .child(status_row("Node.js", met(status.node_ok()), node))
            .child(status_row(
                language::text(cx, "settings.devices.ios"),
                met(status.ios.is_ok()),
                ios,
            ))
            .child(status_row(
                "Android SDK",
                met(status.android_sdk.is_some()),
                android,
            ))
            .child(status_row(
                "ffmpeg",
                met(status.ffmpeg.is_some()),
                match &status.ffmpeg {
                    Some(path) => path.display().to_string(),
                    None => language::text(cx, "settings.devices.ffmpeg_missing"),
                },
            ))
            .when(ffmpeg_missing, |d| {
                d.child(
                    actions().mt_2().child(
                        ActionButton::new("devices-ffmpeg")
                            .small()
                            .secondary()
                            .icon(Icon::new(IconName::SquareTerminal))
                            .label(format!(
                                "{} ({})",
                                language::text(cx, "settings.devices.install_ffmpeg"),
                                setup::ffmpeg_command()
                            ))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(SettingsEvent::Setup(OnboardingEvent::Terminal(
                                    setup::ffmpeg_command().to_string(),
                                )))
                            })),
                    ),
                )
            })
            .when_some(self.devices.job.clone(), |d, job| {
                d.child(
                    h_flex()
                        .pt_2()
                        .gap_2()
                        .text_xs()
                        .text_color(ui::muted())
                        .child(Spinner::new().xsmall().color(ui::accent()))
                        .child(format!("{job}…")),
                )
            })
            .when(!self.devices.log.is_empty(), |d| {
                d.child(
                    ui::well_box().mt_2().px_3().py_2().gap_0p5().children(
                        self.devices
                            .log
                            .iter()
                            .map(|line| div().text_color(ui::muted()).child(line.clone())),
                    ),
                )
            })
            .when_some(self.devices.note.clone(), |d, (text, ok)| {
                d.child(
                    div()
                        .pt_2()
                        .child(note(if ok { Tone::Success } else { Tone::Danger }, text)),
                )
            })
    }
}
