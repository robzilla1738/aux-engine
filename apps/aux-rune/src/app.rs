//! The window: Rune chrome, the shell model, and the AppKit attachment boundary.
//!
//! One AppKit loop, driven from Rune's `poll`. Each frame: read where Rune says focus is, advance
//! the shell by one step, then perform the native effects it asked for. Nothing nests a pump.
//! The only unsafe calls are the guarded attach/detach/probe operations in [`crate::host`].
//!
//! Focus ownership is read from Rune, never assumed: if Rune's focus is the address field the
//! page gets no keys, and if it is anywhere else the page keeps the keyboard. Clicks on the page
//! steal AppKit's first responder, Rune reports the focus change on the next frame, and the field
//! becomes a passive display — no double ownership.

#![deny(unsafe_code)]

use std::collections::BTreeMap;

use rune::Tx;

use crate::driver::Driver;
use crate::host::{Attachment, HostError};
use crate::shell::{Effect, Shell, TabId};

/// The window state.
pub struct App {
    shell: Shell,
    attachments: BTreeMap<TabId, Attachment>,
    scale: f64,
    driver: Driver,
    status: String,
    refresh_hz: u32,
    last_frame_us: u64,
    poll_intervals: Vec<u64>,
    afterwards_at: u64,
    attach_errors: u64,
    paints: u64,
    idle_frames: u64,
    frames: u64,
}

impl App {
    /// Builds the window: engine, first tab, scenario.
    ///
    /// # Errors
    /// Propagates engine or page-creation failures as text.
    pub fn new() -> Result<Self, String> {
        crate::page_view::reset_counters();
        let shell = Shell::new().map_err(|error| error.to_string())?;
        Ok(Self {
            shell,
            attachments: BTreeMap::new(),
            scale: 2.0,
            driver: Driver::new(),
            status: "starting".to_owned(),
            refresh_hz: 60,
            last_frame_us: 0,
            poll_intervals: Vec::new(),
            afterwards_at: 0,
            attach_errors: 0,
            paints: 0,
            idle_frames: 0,
            frames: 0,
        })
    }

    /// The model, for the view function and the driver.
    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    /// The model, mutably.
    pub fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    /// The scenario driver.
    pub fn driver_mut(&mut self) -> &mut Driver {
        &mut self.driver
    }

    /// Chrome status line.
    pub fn status(&self) -> &str {
        &self.status
    }

    /// Attach failures so far.
    #[must_use]
    pub fn attach_errors(&self) -> u64 {
        self.attach_errors
    }

    /// Paint effects executed.
    #[must_use]
    pub fn paints(&self) -> u64 {
        self.paints
    }

    /// Frames where the shell asked for nothing.
    #[must_use]
    pub fn idle_frames(&self) -> u64 {
        self.idle_frames
    }

    /// Frames run.
    #[must_use]
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The live attachment for a tab, if any.
    #[must_use]
    pub fn attachment(&self, tab: TabId) -> Option<&Attachment> {
        self.attachments.get(&tab)
    }

    /// Every attached tab, for leak checks.
    #[must_use]
    pub fn attachment_count(&self) -> usize {
        self.attachments.len()
    }

    /// Runs one frame.
    pub fn pump(&mut self, tx: &mut Tx) -> bool {
        let now = crate::timing::now_us();
        if self.last_frame_us != 0 {
            self.poll_intervals
                .push(now.saturating_sub(self.last_frame_us));
        }
        self.last_frame_us = now;
        self.frames = self.frames.saturating_add(1);
        if let Some((class, at)) = crate::page_view::take_input() {
            self.shell.note_input(class, at);
        }
        self.read_focus(tx);
        let mut driver = std::mem::take(&mut self.driver);
        driver.step(self, tx);
        self.driver = driver;
        let stepped = self.shell.step();
        for effect in stepped.effects {
            self.perform(effect);
        }
        self.sync_geometry();
        // A view must always carry the subtree of the document it shows; re-install if it lost it.
        if let Some(tab) = self.shell.active()
            && let Some(attachment) = self.attachments.get(&tab)
            && let Some(pane) = self.shell.pane(tab)
            && !pane.a11y().is_empty()
            && crate::page_view::a11y_count(attachment.view()) == 0
        {
            attachment.set_a11y(pane.a11y());
        }
        // Re-publish every frame: Rune re-applies its own native-view state after our turn.
        if let Some(tab) = self.shell.active()
            && let Some(attachment) = self.attachments.get(&tab)
        {
            attachment.publish_a11y();
        }
        // Rune only creates the container once it has laid the element out, so the first attach of
        // a new pane can legitimately arrive before the slot is in a window. Retry each frame.
        if let Some(tab) = self.shell.active()
            && self.shell.awaiting_attach(tab)
            && !self.attachments.contains_key(&tab)
        {
            self.attach(tab);
        }
        if !stepped.dirty {
            self.idle_frames = self.idle_frames.saturating_add(1);
        }
        stepped.dirty
    }

    /// Whether the post-run phase has started.
    #[must_use]
    pub fn afterwards_started(&self) -> bool {
        self.afterwards_at != 0
    }

    /// Marks the post-run phase and returns the frame it started at.
    pub fn start_afterwards(&mut self) {
        self.afterwards_at = self.frames.max(1);
        if std::env::var_os("AUX_RUNE_HOLD").is_some() {
            eprintln!("aux-rune: holding the window");
        }
    }

    /// Frames run since the post-run phase started.
    #[must_use]
    pub fn frames_since_afterwards(&self) -> u64 {
        self.frames.saturating_sub(self.afterwards_at)
    }

    /// Whether the scenario has finished.
    #[must_use]
    pub fn driver_finished(&self) -> bool {
        self.driver.finished()
    }

    /// Whether the loop should keep running rather than rest.
    #[must_use]
    pub fn needs_frame(&self) -> bool {
        self.shell.work_immediate() || !self.driver.finished()
    }

    fn read_focus(&mut self, tx: &Tx) {
        let focused = tx.focused();
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!("  focus: {focused:?}");
        }
        let field = focused == Some(crate::chrome::FIELD_KEY);
        if field && !self.shell.field_focused() {
            // Hand AppKit's responder back so typed characters reach Rune's field, not the page.
            if let Some(attachment) = self
                .shell
                .active()
                .and_then(|tab| self.attachments.get(&tab))
                && attachment.release_first_responder()
                && std::env::var_os("AUX_RUNE_TRACE").is_some()
            {
                eprintln!("  focus: responder handed back to chrome");
            }
        }
        self.shell.set_field_focused(field);
    }

    fn perform(&mut self, effect: Effect) {
        match effect {
            Effect::Attach { tab } => self.attach(tab),
            Effect::Detach { tab } => {
                if let Some(mut attachment) = self.attachments.remove(&tab) {
                    attachment.detach();
                }
            }
            Effect::Blit { tab } => {
                let bitmap = self
                    .shell
                    .pane(tab)
                    .map(|pane| pane.bitmap().0.to_vec())
                    .unwrap_or_default();
                let (extent, damage) = self
                    .shell
                    .pane(tab)
                    .map(|pane| {
                        let (_, extent, damage) = pane.bitmap();
                        (extent, damage)
                    })
                    .unwrap_or((ae_embed::host::PixelExtent::new(0, 0), None));
                if let Some(attachment) = self.attachments.get(&tab) {
                    attachment.blit(&bitmap, extent, damage);
                }
            }
            Effect::A11y { tab } => {
                let handles = self.shell.pane(tab).map(|pane| pane.a11y().to_vec());
                if let (Some(attachment), Some(handles)) = (self.attachments.get(&tab), handles) {
                    attachment.set_a11y(&handles);
                }
            }
            Effect::Paint { tab } => {
                let content = self.shell.pane(tab).map(|pane| pane.content().clone());
                if let (Some(attachment), Some(content)) = (self.attachments.get(&tab), content) {
                    attachment.show(content);
                    self.paints = self.paints.saturating_add(1);
                }
            }
            Effect::FocusPage { tab } => {
                if let Some(attachment) = self.attachments.get(&tab) {
                    let _ = attachment.focus_host();
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn attach(&mut self, tab: TabId) {
        let Some(native) = self.shell.pane(tab).map(|pane| pane.native().clone()) else {
            return;
        };
        // A recovery replaces the view behind the same slot, so an existing native view is rebuilt.
        if let Some(mut existing) = self.attachments.remove(&tab) {
            existing.detach();
        }
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!(
                "  attach: tab={} slot={:?} backed={} in_window={}",
                tab.raw(),
                crate::shell::SlotId(native.id().get()),
                native.is_backed(),
                native.in_window()
            );
        }
        // SAFETY: `poll` runs on the AppKit main thread inside Rune's own frame.
        match unsafe { Attachment::attach(&native) } {
            Ok(attachment) => {
                let bounds = attachment.container_bounds();
                let (width, height) = (bounds[2] as f32, bounds[3] as f32);
                let scale = attachment
                    .window()
                    .map(crate::host::backing_scale)
                    .filter(|scale| *scale > 0.0)
                    .unwrap_or(self.scale);
                self.scale = scale;
                match self.shell.attached(tab, width, height, scale) {
                    Ok(()) => {
                        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                            eprintln!(
                                "  attach ok: tab={} gen={:?}",
                                tab.raw(),
                                self.shell
                                    .pane(tab)
                                    .and_then(|pane| pane.binding())
                                    .map(|b| b.generation)
                            );
                        }
                        if let Some(window) = attachment.window() {
                            crate::host::make_key(window);
                            let _ = crate::host::set_backing_scale(window, scale);
                            if let Some(hz) = crate::host::refresh_hz(window) {
                                self.shell.set_refresh_us(1_000_000 / u64::from(hz));
                                self.refresh_hz = hz;
                            }
                        }
                        if let Some(content) =
                            self.shell.pane(tab).map(|pane| pane.content().clone())
                        {
                            attachment.show(content);
                        }
                        self.attachments.insert(tab, attachment);
                    }
                    Err(error) => {
                        self.attach_errors = self.attach_errors.saturating_add(1);
                        self.status = format!("bind: {}", error.label());
                        self.shell.attach_failed(tab, error.to_string());
                        let mut attachment = attachment;
                        attachment.detach();
                    }
                }
            }
            Err(error) => {
                // `NotInWindow` just means Rune has not laid the element out yet.
                if std::env::var_os("AUX_RUNE_TRACE").is_some() {
                    eprintln!("aux-rune: attach failed: {error:?}");
                }
                if error != HostError::NotInWindow {
                    self.attach_errors = self.attach_errors.saturating_add(1);
                    self.status = format!("attach: {}", describe(&error));
                }
            }
        }
    }

    fn sync_geometry(&mut self) {
        let tabs: Vec<(TabId, f32, f32, f64)> = self
            .attachments
            .iter()
            .map(|(tab, attachment)| {
                let bounds = attachment.container_bounds();
                let scale = attachment
                    .window()
                    .map(crate::host::backing_scale)
                    .filter(|scale| *scale > 0.0)
                    .unwrap_or(self.scale);
                (*tab, bounds[2] as f32, bounds[3] as f32, scale)
            })
            .collect();
        for (tab, width, height, scale) in tabs {
            if width > 0.0 && height > 0.0 {
                self.scale = scale;
                self.shell.resized(tab, width, height, scale);
            }
        }
    }

    /// Resident footprint of this process in bytes.
    #[must_use]
    pub fn footprint(&self) -> u64 {
        crate::host::footprint_bytes()
    }

    /// `(can become key, is key)` for the window hosting the active page.
    #[must_use]
    pub fn window_state(&self) -> Option<(bool, bool)> {
        let tab = self.shell.active()?;
        let window = self.attachments.get(&tab)?.window()?;
        Some((
            crate::host::can_become_key(window),
            crate::host::is_key(window),
        ))
    }

    /// Poll-loop interval percentiles `(p50, p99, samples)` in microseconds.
    #[must_use]
    pub fn poll_pacing(&self) -> (u64, u64, usize) {
        let (p50, p99, _max) =
            crate::timing::percentiles(&self.poll_intervals).unwrap_or((0, 0, 0));
        (p50, p99, self.poll_intervals.len())
    }

    /// Display refresh rate in hertz as the window reported it.
    #[must_use]
    pub fn refresh_hz(&self) -> u32 {
        self.refresh_hz
    }

    /// The backing scale in force.
    #[must_use]
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Types `text` into the focused target through AppKit.
    ///
    /// The arrival timestamp is taken here, before the synthetic event is built, so the chrome
    /// latency receipt measures the same span Q does: event in, frame out.
    pub fn type_text(&mut self, text: &str) -> u32 {
        let field_first = self.shell.field_focused();
        let mut typed = 0_u32;
        for character in text.chars() {
            if field_first {
                self.shell.note_chrome_input(crate::timing::now_us());
            }
            let mut buffer = [0_u8; 4];
            typed = typed.saturating_add(self.type_one(character.encode_utf8(&mut buffer)));
            let _ = buffer;
        }
        typed
    }

    fn type_one(&mut self, character: &str) -> u32 {
        let Some(tab) = self.shell.active() else {
            return 0;
        };
        self.attachments
            .get(&tab)
            .map_or(0, |attachment| attachment.type_text(character))
    }

    /// Presses Return through AppKit (native key path, for the page).
    pub fn press_return(&mut self) -> bool {
        let Some(tab) = self.shell.active() else {
            return false;
        };
        if self.shell.field_focused() {
            self.shell.note_chrome_input(crate::timing::now_us());
        }
        self.attachments.get(&tab).is_some_and(|a| a.press_return())
    }

    /// Sends one key to the field, timestamping the arrival first.
    pub fn send_field_key(&mut self, tx: &mut Tx, character: char) {
        self.shell.note_chrome_input(crate::timing::now_us());
        tx.send_key(rune::KeyEvent {
            key: rune::Key::Text(character.to_string()),
            mods: rune::Mods::default(),
        });
    }

    /// Focuses the address field, handing AppKit's responder back from the page first.
    pub fn focus_field(&mut self, tx: &mut Tx) {
        if let Some(attachment) = self
            .shell
            .active()
            .and_then(|tab| self.attachments.get(&tab))
        {
            attachment.release_first_responder();
        }
        tx.focus(crate::chrome::FIELD_KEY, true);
    }

    /// Makes the page view the first responder (a real click's effect).
    pub fn focus_page_native(&mut self) -> bool {
        let Some(tab) = self.shell.active() else {
            return false;
        };
        self.attachments.get(&tab).is_some_and(|a| a.focus_host())
    }

    /// Sends a synthetic click at the page centre through the window's event dispatch.
    pub fn click_page(&mut self) -> bool {
        let Some(tab) = self.shell.active() else {
            return false;
        };
        self.attachments.get(&tab).is_some_and(|a| a.click_center())
    }

    /// Frames applied to a pane's view, straight from the model.
    #[must_use]
    pub fn pixels_applied(&self, tab: TabId) -> u64 {
        self.shell.pane(tab).map_or(0, |pane| pane.presented())
    }

    /// Damage of the frame on the pane's view, as the view recorded it.
    #[must_use]
    pub fn damage_of(&self, tab: TabId) -> Option<ae_embed::host::DamageRect> {
        self.attachments
            .get(&tab)
            .and_then(|attachment| crate::page_view::damage_of(attachment.view()))
    }

    /// Accessibility children the view exposes.
    #[must_use]
    pub fn a11y_children(&self, tab: TabId) -> usize {
        let count = self.attachments.get(&tab).map_or(0, |attachment| {
            crate::page_view::a11y_count(attachment.view())
        });
        if std::env::var_os("AUX_RUNE_TRACE").is_some() {
            eprintln!(
                "  a11y read: tab={} attached={} token={} count={count}",
                tab.raw(),
                self.attachments.contains_key(&tab),
                self.attachments
                    .get(&tab)
                    .map_or(0, |a| crate::page_view::token_of(a.view()))
            );
        }
        count
    }

    /// Total accessibility nodes behind the view, top level included.
    #[must_use]
    pub fn a11y_total(&self, tab: TabId) -> usize {
        self.attachments.get(&tab).map_or(0, |attachment| {
            crate::page_view::a11y_total(attachment.view())
        })
    }

    /// The accessibility tree as a screen reader would walk it, in document order.
    #[must_use]
    pub fn dump_a11y(&self, tab: TabId) -> Vec<(u16, String, String, String, usize)> {
        let Some(attachment) = self.attachments.get(&tab) else {
            return Vec::new();
        };
        let view = attachment.view();
        let mut out = Vec::new();
        let mut stack = crate::page_view::a11y_roots(view);
        stack.reverse();
        while let Some(index) = stack.pop() {
            let Some((depth, role, name, help, children)) =
                crate::page_view::a11y_node(view, index)
            else {
                continue;
            };
            let mut kids = crate::page_view::a11y_children_of(view, index);
            kids.reverse();
            stack.extend(kids);
            out.push((depth, role, name, help, children));
        }
        out
    }

    /// Blits a small patch and reports the damage plus the pixels inside and outside it.
    ///
    /// Proves the view honours the damage rectangle: the inside pixel changes, the far one does
    /// not, and the stored damage is exactly the patch.
    pub fn partial_damage_probe(&mut self, tab: TabId) -> Option<(u32, u32, bool)> {
        let (bytes, extent, _) = self.shell.pane(tab)?.bitmap();
        let mut copy = bytes.to_vec();
        let rect = ae_embed::host::DamageRect::new(24, 24, 20, 20);
        let width = extent.width as usize;
        let stride = width * 4;
        for y in rect.y()..(rect.y() + rect.height()) {
            for x in rect.x()..(rect.x() + rect.width()) {
                let offset = y as usize * stride + x as usize * 4;
                copy[offset..offset + 4].copy_from_slice(&[255, 0, 255, 255]);
            }
        }
        let attachment = self.attachments.get(&tab)?;
        let inside_before = crate::page_view::pixel_at(attachment.view(), 30, 30)?;
        let far = (
            extent.width.saturating_sub(4),
            extent.height.saturating_sub(4),
        );
        let outside_before = crate::page_view::pixel_at(attachment.view(), far.0, far.1)?;
        attachment.blit(&copy, extent, Some(rect));
        let inside_after = crate::page_view::pixel_at(attachment.view(), 30, 30)?;
        let outside_after = crate::page_view::pixel_at(attachment.view(), far.0, far.1)?;
        let honoured = crate::page_view::damage_of(attachment.view()) == Some(rect);
        let painted = inside_after == [255, 0, 255, 255] && inside_before != inside_after;
        let untouched = outside_before == outside_after;
        Some((
            rect.width(),
            rect.height(),
            honoured && painted && untouched,
        ))
    }

    /// Key downs the page has received.
    #[must_use]
    pub fn page_key_downs(&self) -> u32 {
        crate::page_view::key_downs()
    }

    /// Whether the active page view holds the first responder.
    #[must_use]
    pub fn page_holds_focus(&self) -> bool {
        let Some(tab) = self.shell.active() else {
            return false;
        };
        self.attachments
            .get(&tab)
            .is_some_and(Attachment::holds_first_responder)
    }
}

fn describe(error: &HostError) -> String {
    error.to_string()
}
