//! Read only while enabled and focused. The controller thread owns Gilrs
//! and hands ordinary actions to Rune's existing keyboard and focus routing.
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use gilrs::{Axis, Button, EventType, Gilrs};
use rune::{Key, KeyEvent, Tx};

use crate::{Page, State};

#[derive(Default)]
pub(crate) struct Controller {
    pub focused: bool,
    events: Option<Reader>,
}

struct Reader {
    _active: Arc<()>,
    events: mpsc::Receiver<Input>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
    Play,
    Fullscreen,
    Previous,
    Next,
    Menu,
    Guide,
    Connected,
    Disconnected,
    Unavailable,
}

fn direction(axis: Axis, value: f32) -> Option<Input> {
    if !value.is_finite() || value.abs() < 0.6 {
        return None;
    }
    match axis {
        Axis::LeftStickX | Axis::RightStickX => Some(if value > 0. {
            Input::Right
        } else {
            Input::Left
        }),
        Axis::LeftStickY | Axis::RightStickY => {
            Some(if value > 0. { Input::Up } else { Input::Down })
        }
        _ => None,
    }
}

fn command(button: Button) -> Option<Input> {
    Some(match button {
        Button::South => Input::Select,
        Button::East => Input::Back,
        Button::West => Input::Play,
        Button::North => Input::Fullscreen,
        Button::DPadUp => Input::Up,
        Button::DPadDown => Input::Down,
        Button::DPadLeft => Input::Left,
        Button::DPadRight => Input::Right,
        Button::LeftTrigger | Button::LeftTrigger2 => Input::Previous,
        Button::RightTrigger | Button::RightTrigger2 => Input::Next,
        Button::Start => Input::Menu,
        Button::Select | Button::Mode => Input::Guide,
        _ => return None,
    })
}

impl Reader {
    fn start(wake: rune::Waker) -> Self {
        let active = Arc::new(());
        let guard = Arc::downgrade(&active);
        let (send, events) = mpsc::sync_channel(24);
        let start = std::thread::Builder::new()
            .name("rune-gamepad".into())
            .spawn(move || {
                let emit = |action| {
                    if send.try_send(action).is_ok() {
                        wake();
                    }
                };
                let Ok(mut pad) = Gilrs::new() else {
                    emit(Input::Unavailable);
                    return;
                };
                let mut held = None;
                let mut repeat = Instant::now();
                while guard.strong_count() > 0 {
                    let timeout = if held.is_none() {
                        Duration::from_millis(500)
                    } else {
                        repeat.saturating_duration_since(Instant::now())
                    };
                    if let Some(event) = pad.next_event_blocking(Some(timeout)) {
                        let id = event.id;
                        let mut handle = |name, action: Option<Input>| {
                            if let Some(action) = action {
                                if held != Some((id, name, action)) {
                                    emit(action);
                                    if matches!(
                                        action,
                                        Input::Up | Input::Left | Input::Down | Input::Right
                                    ) {
                                        held = Some((id, name, action));
                                        repeat = Instant::now() + Duration::from_millis(360);
                                    }
                                }
                            } else if held
                                .is_some_and(|(device, control, _)| id == device && name == control)
                            {
                                held = None;
                            }
                        };
                        match event.event {
                            EventType::ButtonPressed(b, _) => handle(Ok(b), command(b)),
                            EventType::ButtonReleased(b, _) => handle(Ok(b), None),
                            EventType::AxisChanged(axis, v, _)
                                if axis.is_stick() && (v.abs() > 0.6 || v.abs() < 0.35) =>
                            {
                                handle(Err(axis), direction(axis, v));
                            }
                            EventType::Connected => emit(Input::Connected),
                            EventType::Disconnected => {
                                held = None;
                                emit(Input::Disconnected);
                            }
                            _ => {}
                        }
                    }
                    if let Some((_, _, action)) = held
                        && Instant::now() >= repeat
                    {
                        emit(action);
                        repeat = Instant::now() + Duration::from_millis(135);
                    }
                }
            });
        if start.is_err() {
            let (tx, rx) = mpsc::sync_channel(1);
            let _ = tx.send(Input::Unavailable);
            return Self {
                _active: active,
                events: rx,
            };
        }
        Self {
            _active: active,
            events,
        }
    }
}

impl State {
    pub(crate) fn poll_controller(&mut self, tx: &mut Tx) -> bool {
        if self.ephemeral
            || !self.controller.focused
            || !self.core.read().ctx.profile.settings.gamepad_support
        {
            self.controller.events = None;
            return false;
        }
        let reader = self
            .controller
            .events
            .get_or_insert_with(|| Reader::start(self.wake.clone()));
        let events = reader.events.try_iter().collect::<Vec<_>>();
        let changed = !events.is_empty();
        for action in events {
            match action {
                Input::Connected => self.tell("Gamepad connected"),
                Input::Disconnected => self.tell("Gamepad disconnected"),
                Input::Unavailable => self.tell("Gamepad input is unavailable."),
                _ => {
                    if self.session_poll(tx) {
                        break;
                    }
                    self.session.touch();
                    self.controller_input(action, tx);
                }
            }
        }
        changed
    }

    fn controller_input(&mut self, input: Input, tx: &mut Tx) {
        let playing =
            self.playing.as_ref().is_some_and(|p| {
                !p.drawer && matches!(p.cast.panel, crate::casting::Panel::Closed)
            }) && self.menu.is_none();
        let key = match input {
            Input::Up => Key::Up,
            Input::Down => Key::Down,
            Input::Left => Key::Left,
            Input::Right => Key::Right,
            Input::Back => Key::Escape,
            Input::Play | Input::Select if playing => {
                if let Some(p) = &mut self.playing {
                    p.toggle();
                }
                return;
            }
            Input::Select => Key::Enter,
            Input::Fullscreen => Key::Function(11),
            Input::Previous if playing => Key::Left,
            Input::Next if playing => Key::Right,
            Input::Previous | Input::Next => {
                let mut event = KeyEvent {
                    key: Key::Tab,
                    mods: Default::default(),
                };
                event.mods.shift = input == Input::Previous;
                tx.send_key(event);
                return;
            }
            Input::Menu if playing => {
                if let Some(p) = &mut self.playing {
                    p.reveal();
                }
                self.popup("player-options");
                return;
            }
            Input::Menu
                if !matches!(self.page, Page::Login | Page::Profiles)
                    && self.playing.is_none()
                    && self.menu.is_none() =>
            {
                self.popup("account");
                return;
            }
            Input::Guide => Key::Command('g'),
            _ => return,
        };
        tx.send_key(KeyEvent {
            key,
            mods: Default::default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn common_buttons_and_both_sticks_map_to_native_actions() {
        assert_eq!(command(Button::South), Some(Input::Select));
        assert_eq!(command(Button::East), Some(Input::Back));
        assert_eq!(command(Button::West), Some(Input::Play));
        assert_eq!(command(Button::North), Some(Input::Fullscreen));
        assert_eq!(command(Button::Unknown), None);
        assert_eq!(direction(Axis::LeftStickX, 0.89), Some(Input::Right));
        assert_eq!(direction(Axis::RightStickY, -0.7), Some(Input::Down));
        assert_eq!(direction(Axis::LeftStickX, 0.17), None);
        assert_eq!(direction(Axis::RightStickX, f32::NAN), None);
    }
}
