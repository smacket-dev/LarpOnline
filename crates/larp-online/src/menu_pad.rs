//! Xbox controller controls for the Online menu.

use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_DPAD_DOWN,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_STATE, XInputGetState,
};

const STICK_THRESHOLD: i16 = 16_000;
const INITIAL_REPEAT: Duration = Duration::from_millis(350);
const REPEAT: Duration = Duration::from_millis(95);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Action {
    Up = 1,
    Down,
    Confirm,
    Back,
}

impl Action {
    pub(crate) fn from_message(value: usize) -> Option<Self> {
        [Self::Up, Self::Down, Self::Confirm, Self::Back]
            .into_iter().find(|action| *action as usize == value)
    }
}

#[derive(Clone, Copy, Default)]
struct ButtonState {
    buttons: u16,
    stick: i16,
}

#[derive(Default)]
struct Navigation {
    buttons: u16,
    ready: bool,
    direction: Option<Action>,
    repeat_at: Option<Instant>,
}

impl Navigation {
    fn update(&mut self, state: ButtonState, now: Instant) -> Option<Action> {
        let pressed = state.buttons & !self.buttons;
        self.buttons = state.buttons;
        let direction = match (
            state.buttons & XINPUT_GAMEPAD_DPAD_UP != 0 || state.stick > STICK_THRESHOLD,
            state.buttons & XINPUT_GAMEPAD_DPAD_DOWN != 0 || state.stick < -STICK_THRESHOLD,
        ) {
            (true, false) => Some(Action::Up),
            (false, true) => Some(Action::Down),
            _ => None,
        };
        if !self.ready {
            self.ready = direction.is_none()
                && state.buttons & (XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_B) == 0;
            return None;
        }
        if pressed & XINPUT_GAMEPAD_B != 0 {
            return Some(Action::Back);
        }
        if pressed & XINPUT_GAMEPAD_A != 0 {
            return Some(Action::Confirm);
        }
        if direction != self.direction {
            self.direction = direction;
            self.repeat_at = direction.map(|_| now + INITIAL_REPEAT);
            return direction;
        }
        if self.repeat_at.is_some_and(|at| now >= at) {
            self.repeat_at = Some(now + REPEAT);
            return direction;
        }
        None
    }
}

fn read_slot(slot: u32) -> Option<ButtonState> {
    let mut state = XINPUT_STATE::default();
    // SAFETY: XInput writes into the caller's state structure for a slot in 0..4.
    (unsafe { XInputGetState(slot, &mut state) } == 0).then_some(ButtonState {
        buttons: state.Gamepad.wButtons,
        stick: state.Gamepad.sThumbLY,
    })
}

pub(crate) fn poll() {
    let mut next_search = Instant::now();
    let mut slot = None;
    let mut navigation = Navigation::default();
    loop {
        let now = Instant::now();
        if crate::overlay::pad_menu_focus() {
            let state = slot.and_then(read_slot).or_else(|| {
                if now < next_search {
                    return None;
                }
                next_search = now + Duration::from_secs(1);
                let found = (0..4).find_map(|slot| read_slot(slot).map(|state| (slot, state)));
                slot = found.map(|(slot, _)| slot);
                found.map(|(_, state)| state)
            });
            if let Some(state) = state {
                if let Some(action) = navigation.update(state, now) {
                    crate::overlay::send_pad_action(action);
                }
            } else {
                slot = None;
                navigation = Navigation::default();
            }
        } else {
            navigation = Navigation::default();
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_buttons_wait_for_release_when_the_pause_hint_opens() {
        let mut input = Navigation::default();
        let now = Instant::now();
        let a = ButtonState { buttons: XINPUT_GAMEPAD_A, stick: 0 };
        assert_eq!(input.update(a, now), None);
        assert_eq!(input.update(ButtonState::default(), now), None);
        assert_eq!(input.update(a, now), Some(Action::Confirm));
        assert_eq!(input.update(a, now), None);
        let b = ButtonState { buttons: XINPUT_GAMEPAD_B, stick: 0 };
        assert_eq!(input.update(b, now), Some(Action::Back));
    }

    #[test]
    fn analog_input_repeats_after_the_first_delay() {
        let mut input = Navigation::default();
        let now = Instant::now();
        input.update(ButtonState::default(), now);
        let down = ButtonState { buttons: 0, stick: -20_000 };
        assert_eq!(input.update(down, now), Some(Action::Down));
        assert_eq!(input.update(down, now + REPEAT), None);
        assert_eq!(input.update(down, now + INITIAL_REPEAT), Some(Action::Down));
        assert_eq!(input.update(down, now + INITIAL_REPEAT + REPEAT), Some(Action::Down));
    }
}
