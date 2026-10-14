// SPDX-License-Identifier: GPL-2.0-or-later
//! Where a key is, for a windowing layer that only says what it types.
//!
//! eframe's web backend builds its key events from `KeyboardEvent.key` -- the
//! character a key produces just then -- and leaves
//! `egui::Event::Key::physical_key` empty (a `TODO` in eframe 0.35). The native
//! backend, on winit, fills it in. Two things follow here that do not follow
//! there:
//!
//! - A key held while Shift goes down comes up under another name: `;` as
//!   `:`. egui files the keys that are down by name, so the name the key went
//!   down under is never let go.
//! - Where the character is not one egui has a key for -- `@`, `<`, any letter
//!   of a layout that is not Latin -- eframe pushes no event at all. winit
//!   sends such a key under the name of its place.
//!
//! The Instruments dialog's typing keyboard is played by where a key is, and
//! on this backend had no way to know: a key let go under Shift left its note
//! sounding.
//!
//! So this module hears the same DOM events, reads `KeyboardEvent.code` --
//! which key it is, whatever it types -- and before each frame fills in what
//! eframe left out ([`Places::fill`]). The filling-in is kept apart from the
//! wasm-only listener so that it is tested where tests run; the listener is
//! proved in a browser, by `web-e2e/tests/typing-keyboard.spec.js`.

use egui::{Event, Key, Modifiers};

/// The key at the place a DOM `KeyboardEvent.code` names.
///
/// The table egui-winit keeps for winit's physical keys -- the two
/// vocabularies are one, winit's key codes being the W3C's -- so that a key is
/// the same key on either backend. Less the modifier keys, which this backend
/// has never reported and nothing here asks after.
pub(crate) fn place_of(code: &str) -> Option<Key> {
    Some(match code {
        "ArrowDown" => Key::ArrowDown,
        "ArrowLeft" => Key::ArrowLeft,
        "ArrowRight" => Key::ArrowRight,
        "ArrowUp" => Key::ArrowUp,

        "Escape" => Key::Escape,
        "Tab" => Key::Tab,
        "Backspace" => Key::Backspace,
        "Enter" | "NumpadEnter" => Key::Enter,

        "Insert" => Key::Insert,
        "Delete" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,

        "Space" => Key::Space,
        "Comma" => Key::Comma,
        "Period" => Key::Period,
        "Semicolon" => Key::Semicolon,
        "Backslash" => Key::Backslash,
        "Slash" | "NumpadDivide" => Key::Slash,
        "BracketLeft" => Key::OpenBracket,
        "BracketRight" => Key::CloseBracket,
        "Backquote" => Key::Backtick,
        "Quote" => Key::Quote,

        "Cut" => Key::Cut,
        "Copy" => Key::Copy,
        "Paste" => Key::Paste,
        "Minus" | "NumpadSubtract" => Key::Minus,
        "NumpadAdd" => Key::Plus,
        "Equal" => Key::Equals,

        "Digit0" | "Numpad0" => Key::Num0,
        "Digit1" | "Numpad1" => Key::Num1,
        "Digit2" | "Numpad2" => Key::Num2,
        "Digit3" | "Numpad3" => Key::Num3,
        "Digit4" | "Numpad4" => Key::Num4,
        "Digit5" | "Numpad5" => Key::Num5,
        "Digit6" | "Numpad6" => Key::Num6,
        "Digit7" | "Numpad7" => Key::Num7,
        "Digit8" | "Numpad8" => Key::Num8,
        "Digit9" | "Numpad9" => Key::Num9,

        "IntlBackslash" => Key::IntlBackslash,

        _ => {
            // `KeyA` to `KeyZ`, and `F1` to `F35`: egui knows the letter and
            // the function key by those names itself.
            let letter = code
                .strip_prefix("Key")
                .filter(|rest| matches!(rest.as_bytes(), [b'A'..=b'Z']));
            let function = code
                .strip_prefix('F')
                .filter(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
                .map(|_| code);
            return Key::from_name(letter.or(function)?);
        }
    })
}

/// One DOM key event, as the listener heard it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyReport {
    /// The key egui has for what it typed (`KeyboardEvent.key`), if it has
    /// one: the name eframe pushes its event under, or pushes none for want
    /// of.
    pub named: Option<Key>,
    /// The key egui has for where it is (`KeyboardEvent.code`).
    pub place: Option<Key>,
    pub pressed: bool,
    pub modifiers: Modifiers,
}

/// What the keys that are down are down *as*, kept from frame to frame.
#[derive(Debug, Default)]
pub(crate) struct Places {
    /// Each name a key has gone down under and not yet come up from, as
    /// `(place, name)`: what egui has been told is down.
    down: Vec<(Key, Key)>,
}

impl Places {
    /// Fills in, on a frame's `events`, what eframe's web backend leaves out
    /// of the keys `reports` are of. `reports` are the DOM's key events since
    /// the last frame, in order; `focused` is whether the app has the
    /// keyboard.
    ///
    /// - An event eframe pushed is told where its key is (`physical_key`).
    /// - A key that types something egui has no name for, and so got no event,
    ///   is given the one winit would send: the key under its place's name.
    ///   Going down, only as typing is -- with the app focused, and without
    ///   Ctrl, Alt or the command key, where a browser has shortcuts of its
    ///   own that eframe was not asked to hold off.
    /// - A key coming up comes up under every name it went down under, so
    ///   that egui, which files keys by name, is left believing none of them
    ///   held.
    pub(crate) fn fill(
        &mut self,
        events: &mut Vec<Event>,
        reports: impl IntoIterator<Item = KeyReport>,
        focused: bool,
    ) {
        // Events before this have been matched to a report, or passed over.
        let mut cursor = 0;
        for report in reports {
            // The event eframe pushed for it: it has one where it had a name
            // for what the key types, and took the DOM event at all.
            let pushed = report.named.and_then(|name| {
                events[cursor..]
                    .iter()
                    .position(|event| is_unplaced(event, name, report.pressed))
                    .map(|at| (cursor + at, name))
            });
            if let Some((at, _)) = pushed {
                if let Event::Key { physical_key, .. } = &mut events[at] {
                    *physical_key = report.place;
                }
                cursor = at + 1;
            }
            let Some(place) = report.place else { continue };
            let event = |name: Key| Event::Key {
                key: name,
                physical_key: Some(place),
                pressed: report.pressed,
                repeat: false,
                modifiers: report.modifiers,
            };

            if report.pressed {
                let name = match (pushed, report.named) {
                    (Some((_, name)), _) => name,
                    // eframe left the event alone: it is not ours either.
                    (None, Some(_)) => continue,
                    (None, None) => {
                        let Modifiers {
                            alt,
                            ctrl,
                            mac_cmd,
                            command,
                            ..
                        } = report.modifiers;
                        if !focused || alt || ctrl || mac_cmd || command {
                            continue;
                        }
                        events.insert(cursor, event(place));
                        cursor += 1;
                        place
                    }
                };
                if !self.down.contains(&(place, name)) {
                    self.down.push((place, name));
                }
            } else {
                let came_up_as = pushed.map(|(_, name)| name);
                for &(_, name) in self.down.iter().filter(|&&(p, _)| p == place) {
                    if Some(name) != came_up_as {
                        events.insert(cursor, event(name));
                        cursor += 1;
                    }
                }
                self.down.retain(|&(p, _)| p != place);
            }
        }
        // The page lost the keyboard, and the key-ups with it. egui forgets
        // every key then; so does this.
        if !focused {
            self.down.clear();
        }
    }
}

/// Whether `event` is the event eframe pushes for a key that types `name`
/// going down or coming up, not yet told where its key is.
fn is_unplaced(event: &Event, name: Key, going_down: bool) -> bool {
    matches!(
        event,
        Event::Key { key, pressed, physical_key: None, .. }
            if *key == name && *pressed == going_down
    )
}

#[cfg(target_arch = "wasm32")]
pub(crate) use dom::PlacedKeys;

/// The half that needs a browser: the listener, and the app that wraps
/// another to fill its key events in.
#[cfg(target_arch = "wasm32")]
mod dom {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    use super::{KeyReport, Places, place_of};

    /// How many key events may wait for a frame. A frame follows a key event
    /// at once; this only bounds what a page that has stopped drawing piles
    /// up.
    const WAITING_MAX: usize = 256;

    type Listener = Closure<dyn FnMut(web_sys::KeyboardEvent)>;

    /// An app whose key events say where their keys are. See the module note.
    pub(crate) struct PlacedKeys {
        inner: Box<dyn eframe::App>,
        /// What the listeners have heard since the last frame.
        waiting: Rc<RefCell<VecDeque<KeyReport>>>,
        places: Places,
        /// The DOM listeners, kept alive for the page's lifetime.
        _listeners: [Listener; 2],
    }

    impl PlacedKeys {
        /// Wraps `app`, listening for the document's key events. Returns `app`
        /// as it was if there is no document to listen to.
        #[must_use]
        pub(crate) fn attach(
            app: Box<dyn eframe::App>,
            ctx: egui::Context,
        ) -> Box<dyn eframe::App> {
            let Some(document) = web_sys::window().and_then(|window| window.document()) else {
                return app;
            };
            let waiting = Rc::new(RefCell::new(VecDeque::new()));
            let listener = |pressed: bool| -> Listener {
                let waiting = Rc::clone(&waiting);
                let ctx = ctx.clone();
                Closure::new(move |event: web_sys::KeyboardEvent| {
                    // As eframe: a key the IME is composing with is the IME's.
                    if pressed && (event.is_composing() || event.key_code() == 229) {
                        return;
                    }
                    let report = KeyReport {
                        named: egui::Key::from_name(&event.key()),
                        place: place_of(&event.code()),
                        pressed,
                        // As eframe reads them.
                        modifiers: egui::Modifiers {
                            alt: event.alt_key(),
                            ctrl: event.ctrl_key(),
                            shift: event.shift_key(),
                            mac_cmd: event.meta_key(),
                            command: event.ctrl_key() || event.meta_key(),
                        },
                    };
                    let mut waiting = waiting.borrow_mut();
                    if waiting.len() == WAITING_MAX {
                        waiting.pop_front();
                    }
                    waiting.push_back(report);
                    // eframe asks for a frame only for a key it has a name for.
                    if report.named.is_none() {
                        ctx.request_repaint();
                    }
                })
            };
            let listeners = [listener(true), listener(false)];
            for (name, listener) in ["keydown", "keyup"].into_iter().zip(&listeners) {
                // Capturing: heard on the way down to whichever element has
                // the keyboard -- the canvas, or the hidden input eframe types
                // text through -- whatever eframe's own listener there does
                // with the event afterwards.
                let added = document.add_event_listener_with_callback_and_bool(
                    name,
                    listener.as_ref().unchecked_ref(),
                    true,
                );
                if added.is_err() {
                    log::warn!("could not listen for {name}; keys will be known by name only");
                }
            }
            Box::new(Self {
                inner: app,
                waiting,
                places: Places::default(),
                _listeners: listeners,
            })
        }
    }

    // Every method, not only the ones the app inside is known to have: a
    // wrapper that leaves one defaulted swallows it in silence.
    impl eframe::App for PlacedKeys {
        fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
            self.inner.logic(ctx, frame);
        }

        fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
            self.inner.ui(ui, frame);
        }

        fn save(&mut self, storage: &mut dyn eframe::Storage) {
            self.inner.save(storage);
        }

        fn on_exit(&mut self) {
            self.inner.on_exit();
        }

        fn auto_save_interval(&self) -> std::time::Duration {
            self.inner.auto_save_interval()
        }

        fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
            self.inner.clear_color(visuals)
        }

        fn persist_egui_memory(&self) -> bool {
            self.inner.persist_egui_memory()
        }

        fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
            let heard: Vec<KeyReport> = self.waiting.borrow_mut().drain(..).collect();
            self.places
                .fill(&mut raw_input.events, heard, raw_input.focused);
            self.inner.raw_input_hook(ctx, raw_input);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The event eframe's web backend pushes for a key that types `name`.
    fn pushed(name: Key, pressed: bool) -> Event {
        Event::Key {
            key: name,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// The event a frame should end up with: `name`, at `place`.
    fn placed(name: Key, place: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key: name,
            physical_key: Some(place),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    fn report(named: Option<Key>, place: Key, pressed: bool, modifiers: Modifiers) -> KeyReport {
        KeyReport {
            named,
            place: Some(place),
            pressed,
            modifiers,
        }
    }

    /// One frame: eframe's `events` and the DOM's `reports`, filled in.
    fn frame(places: &mut Places, mut events: Vec<Event>, reports: &[KeyReport]) -> Vec<Event> {
        places.fill(&mut events, reports.iter().copied(), true);
        events
    }

    #[test]
    fn a_code_is_the_key_winit_would_call_it() {
        assert_eq!(place_of("KeyQ"), Some(Key::Q));
        assert_eq!(place_of("KeyZ"), Some(Key::Z));
        assert_eq!(place_of("Digit2"), Some(Key::Num2));
        assert_eq!(place_of("Numpad2"), Some(Key::Num2));
        assert_eq!(place_of("Semicolon"), Some(Key::Semicolon));
        assert_eq!(place_of("Comma"), Some(Key::Comma));
        assert_eq!(place_of("Period"), Some(Key::Period));
        assert_eq!(place_of("Slash"), Some(Key::Slash));
        assert_eq!(place_of("BracketLeft"), Some(Key::OpenBracket));
        assert_eq!(place_of("Backquote"), Some(Key::Backtick));
        assert_eq!(place_of("F5"), Some(Key::F5));
        assert_eq!(place_of("F35"), Some(Key::F35));
        // No place for the modifiers, nor for a code that is not one: the
        // letter rule takes `Key` and one letter, the function rule digits.
        for code in ["ShiftLeft", "ControlRight", "MetaLeft", "AltRight"] {
            assert_eq!(place_of(code), None, "{code}");
        }
        for code in [
            "",
            "Unidentified",
            "Key",
            "KeyAB",
            "Keya",
            "Key2",
            "Key;",
            "Fn",
            "Find",
            "F",
            "A",
            "2",
            ";",
        ] {
            assert_eq!(place_of(code), None, "{code}");
        }
    }

    /// Every key the typing keyboard plays has a place: the whole point.
    #[test]
    fn every_key_of_the_typing_keyboard_has_a_code() {
        let letters = "ZSXDCVGBHNJMLQWERTYUIOP";
        for letter in letters.chars() {
            let code = format!("Key{letter}");
            assert_eq!(
                place_of(&code),
                Key::from_name(&letter.to_string()),
                "{code}"
            );
            assert!(place_of(&code).is_some(), "{code}");
        }
        for digit in [2, 3, 5, 6, 7, 9, 0] {
            let code = format!("Digit{digit}");
            assert_eq!(
                place_of(&code),
                Key::from_name(&digit.to_string()),
                "{code}"
            );
        }
    }

    #[test]
    fn an_event_eframe_pushed_is_told_where_its_key_is() {
        let mut places = Places::default();
        let events = frame(
            &mut places,
            vec![pushed(Key::Q, true)],
            &[report(Some(Key::Q), Key::Q, true, Modifiers::NONE)],
        );
        assert_eq!(events, [placed(Key::Q, Key::Q, true, Modifiers::NONE)]);
        // On a layout where the key in Q's place types an A.
        let events = frame(
            &mut places,
            vec![pushed(Key::A, true)],
            &[report(Some(Key::A), Key::Q, true, Modifiers::NONE)],
        );
        assert_eq!(events, [placed(Key::A, Key::Q, true, Modifiers::NONE)]);
    }

    /// `;` held while Shift goes down comes up as `:`. The event says where
    /// the key is, and the name it went down under comes up as well.
    #[test]
    fn a_key_renamed_while_held_comes_up_under_the_name_it_went_down_as() {
        let mut places = Places::default();
        frame(
            &mut places,
            vec![pushed(Key::Semicolon, true)],
            &[report(
                Some(Key::Semicolon),
                Key::Semicolon,
                true,
                Modifiers::NONE,
            )],
        );
        let events = frame(
            &mut places,
            vec![pushed(Key::Colon, false)],
            &[report(
                Some(Key::Colon),
                Key::Semicolon,
                false,
                Modifiers::SHIFT,
            )],
        );
        assert_eq!(
            events,
            [
                placed(Key::Colon, Key::Semicolon, false, Modifiers::NONE),
                placed(Key::Semicolon, Key::Semicolon, false, Modifiers::SHIFT),
            ]
        );
        // And nothing is owed afterwards: the key is up.
        let events = frame(
            &mut places,
            vec![pushed(Key::Semicolon, false)],
            &[report(
                Some(Key::Semicolon),
                Key::Semicolon,
                false,
                Modifiers::NONE,
            )],
        );
        assert_eq!(
            events,
            [placed(
                Key::Semicolon,
                Key::Semicolon,
                false,
                Modifiers::NONE
            )]
        );
    }

    /// `2` held while Shift goes down comes up as `@`, which egui has no key
    /// for: eframe pushes nothing, and the release has to be made here.
    #[test]
    fn a_key_that_comes_up_nameless_still_comes_up() {
        let mut places = Places::default();
        frame(
            &mut places,
            vec![pushed(Key::Num2, true)],
            &[report(Some(Key::Num2), Key::Num2, true, Modifiers::NONE)],
        );
        let events = frame(
            &mut places,
            Vec::new(),
            &[report(None, Key::Num2, false, Modifiers::SHIFT)],
        );
        assert_eq!(
            events,
            [placed(Key::Num2, Key::Num2, false, Modifiers::SHIFT)]
        );
        // A key that was never heard to go down has nothing to come up from.
        let events = frame(
            &mut places,
            Vec::new(),
            &[report(None, Key::Num3, false, Modifiers::SHIFT)],
        );
        assert_eq!(events, []);
    }

    /// With Shift already down, `2` types `@` from the start. winit would send
    /// the key under its place's name; so does this, beside eframe's text.
    #[test]
    fn a_key_with_no_name_goes_down_under_its_places() {
        let mut places = Places::default();
        let text = Event::Text("@".to_owned());
        let events = frame(
            &mut places,
            vec![text.clone()],
            &[report(None, Key::Num2, true, Modifiers::SHIFT)],
        );
        assert_eq!(
            events,
            [placed(Key::Num2, Key::Num2, true, Modifiers::SHIFT), text]
        );
        // Shift let go first: it comes up as `2`, and only once.
        let events = frame(
            &mut places,
            vec![pushed(Key::Num2, false)],
            &[report(Some(Key::Num2), Key::Num2, false, Modifiers::NONE)],
        );
        assert_eq!(
            events,
            [placed(Key::Num2, Key::Num2, false, Modifiers::NONE)]
        );
    }

    /// A browser has shortcuts of its own under Ctrl, Alt and the command
    /// key, and eframe did not ask it to hold off for a key it had no name
    /// for. Making the key up here would do both things at once.
    #[test]
    fn a_nameless_key_is_not_made_up_under_a_shortcut_modifier_or_unfocused() {
        for modifiers in [
            Modifiers::CTRL,
            Modifiers::ALT,
            Modifiers::COMMAND,
            Modifiers::MAC_CMD,
        ] {
            let mut places = Places::default();
            let events = frame(
                &mut places,
                Vec::new(),
                &[report(None, Key::S, true, modifiers)],
            );
            assert_eq!(events, [], "{modifiers:?}");
            // Nor, then, does it have anything to come up from.
            let events = frame(
                &mut places,
                Vec::new(),
                &[report(None, Key::S, false, Modifiers::NONE)],
            );
            assert_eq!(events, []);
        }

        let mut places = Places::default();
        let mut events = Vec::new();
        let typed = [report(None, Key::S, true, Modifiers::NONE)];
        places.fill(&mut events, typed, false);
        assert_eq!(events, [], "the app does not have the keyboard");
    }

    /// Several keys in one frame, between events that are no key's: each
    /// report finds its own event, in order, and the made-up one falls
    /// between its neighbours.
    #[test]
    fn a_frames_keys_keep_their_order() {
        let mut places = Places::default();
        let moved = Event::PointerMoved(egui::pos2(1.0, 2.0));
        let events = frame(
            &mut places,
            vec![pushed(Key::Q, true), moved.clone(), pushed(Key::W, true)],
            &[
                report(Some(Key::Q), Key::Q, true, Modifiers::SHIFT),
                report(None, Key::Num2, true, Modifiers::SHIFT),
                report(Some(Key::W), Key::W, true, Modifiers::SHIFT),
            ],
        );
        assert_eq!(
            events,
            [
                placed(Key::Q, Key::Q, true, Modifiers::NONE),
                placed(Key::Num2, Key::Num2, true, Modifiers::SHIFT),
                moved,
                placed(Key::W, Key::W, true, Modifiers::NONE),
            ]
        );
    }

    /// What eframe makes up itself -- it lets go of every key when Ctrl or
    /// the command key comes up -- has no report, and passes as it is. So
    /// does an event for a report eframe did not take, and a report with no
    /// place (an on-screen keyboard gives none).
    #[test]
    fn what_has_no_report_or_no_place_is_left_alone() {
        let mut places = Places::default();
        let flushed = vec![pushed(Key::Q, false), pushed(Key::E, false)];
        assert_eq!(frame(&mut places, flushed.clone(), &[]), flushed);

        // A key-down eframe ignored (the IME had it): no event to place, and
        // none made up for a key that does have a name.
        let events = frame(
            &mut places,
            Vec::new(),
            &[report(Some(Key::Q), Key::Q, true, Modifiers::NONE)],
        );
        assert_eq!(events, []);

        let nowhere = KeyReport {
            named: Some(Key::Q),
            place: None,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        let events = frame(&mut places, vec![pushed(Key::Q, true)], &[nowhere]);
        assert_eq!(events, [pushed(Key::Q, true)]);
    }

    /// Losing the keyboard loses the key-ups. Nothing is carried across it.
    #[test]
    fn losing_the_keyboard_forgets_every_key() {
        let mut places = Places::default();
        frame(
            &mut places,
            vec![pushed(Key::Num2, true)],
            &[report(Some(Key::Num2), Key::Num2, true, Modifiers::NONE)],
        );
        let mut events = Vec::new();
        places.fill(&mut events, [], false);
        // The key-up arrives later, nameless: there is nothing to let go of.
        let events = frame(
            &mut places,
            Vec::new(),
            &[report(None, Key::Num2, false, Modifiers::SHIFT)],
        );
        assert_eq!(events, []);
    }
}
