//! Navigation from Larp?s normalized controller input.

use std::time::{Duration, Instant};

// Bits supplied by LarpRegisterOnlinePauseHintV2.
const UP: u32 = 1;
const DOWN: u32 = 2;
const CONFIRM: u32 = 4;
const BACK: u32 = 8;
const CONTROLS: u32 = UP | DOWN | CONFIRM | BACK;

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

#[derive(Default)]
pub(crate) struct Navigation {
    buttons: u32,
    ready: bool,
    direction: Option<Action>,
    repeat_at: Option<Instant>,
}

impl Navigation {
    pub(crate) fn update(&mut self, buttons: u32, now: Instant) -> Option<Action> {
        let buttons = buttons & CONTROLS;
        let pressed = buttons & !self.buttons;
        self.buttons = buttons;
        if !self.ready {
            self.ready = buttons == 0;
            return None;
        }
        if pressed & BACK != 0 {
            return Some(Action::Back);
        }
        if pressed & CONFIRM != 0 {
            return Some(Action::Confirm);
        }
        let direction = match buttons & (UP | DOWN) {
            UP => Some(Action::Up),
            DOWN => Some(Action::Down),
            _ => None,
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_buttons_wait_for_release_when_the_pause_hint_opens() {
        let mut input = Navigation::default();
        let now = Instant::now();
        let a = CONFIRM;
        assert_eq!(input.update(a, now), None);
        assert_eq!(input.update(0, now), None);
        assert_eq!(input.update(a, now), Some(Action::Confirm));
        assert_eq!(input.update(a, now), None);
        let b = BACK;
        assert_eq!(input.update(b, now), Some(Action::Back));
    }

    #[test]
    fn direction_repeats_after_the_first_delay() {
        let mut input = Navigation::default();
        let now = Instant::now();
        input.update(0, now);
        let down = DOWN;
        assert_eq!(input.update(down, now), Some(Action::Down));
        assert_eq!(input.update(down, now + REPEAT), None);
        assert_eq!(input.update(down, now + INITIAL_REPEAT), Some(Action::Down));
        assert_eq!(input.update(down, now + INITIAL_REPEAT + REPEAT), Some(Action::Down));
    }
}
