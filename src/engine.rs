//! Pure session behavior. Each pump advances only the top action once; paused
//! actions retain their phase and absolute deadline, including overdue waits.
use std::collections::VecDeque;

use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

use crate::{Control, Direction, Event, Key, MouseButton, Output, Platform, Snapshot};

const GAME: &str = "FSD-Win64-Shipping.exe";
const CHUNK_POWER: u32 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Desktop,
    Game,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Rapid {
    Space,
    E,
    Primary,
    Secondary,
}

impl Rapid {
    fn held(self, state: Snapshot) -> bool {
        match self {
            Self::Space => state.held(Control::Rear),
            Self::E => state.held(Control::Front) && state.held(Control::Rear),
            Self::Primary => state.held(Control::Front) && state.held(Control::Primary),
            Self::Secondary => state.held(Control::Front) && state.held(Control::Secondary),
        }
    }
    fn output(self) -> Output {
        match self {
            Self::Space => Output::KeyTap(Key::Space),
            Self::E => Output::KeyTap(Key::E),
            Self::Primary => Output::Click(MouseButton::Primary),
            Self::Secondary => Output::Click(MouseButton::Secondary),
        }
    }
}

// No 2^power-sized integer or list is ever constructed. A large group contains
// exactly 2^(power - CHUNK_POWER) chunks; completed.bits() detects the last one.
struct Group {
    power: BigUint,
    completed: BigUint,
    direction: Direction,
    delay: u64,
}

impl Group {
    fn chunk_power(&self) -> u32 {
        self.power
            .to_u32()
            .map_or(CHUNK_POWER, |power| power.min(CHUNK_POWER))
    }
    fn advance(&mut self) -> bool {
        if self
            .power
            .to_u32()
            .is_some_and(|power| power <= CHUNK_POWER)
        {
            return true;
        }
        self.completed += 1u32;
        self.completed
            .bits()
            .checked_add(u64::from(CHUNK_POWER) - 1)
            .is_some_and(|power| self.power.to_u64() == Some(power))
    }
}

struct Scroll {
    selected: Control,
    window: Option<u64>,
    group: Option<Group>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DepositPhase {
    ReleaseR,
    ReleaseCtrl,
    NextCycle,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AxePhase {
    Cancel,
    NextCycle,
}

enum Kind {
    Scroll(Scroll),
    Rapid(Rapid),
    Deposit(DepositPhase),
    Axe(AxePhase),
}

impl Kind {
    fn same_action(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Scroll(_), Self::Scroll(_))
            | (Self::Deposit(_), Self::Deposit(_))
            | (Self::Axe(_), Self::Axe(_)) => true,
            (Self::Rapid(a), Self::Rapid(b)) => a == b,
            _ => false,
        }
    }
}

struct Action {
    kind: Kind,
    due: u64,
    wait: u64,
    owner: u64,
}

pub struct Engine {
    profile: Profile,
    level: BigUint,
    units: i8,
    stopped: Option<u64>,
    actions: Vec<Action>,
    consumed: [bool; 7],
    activations: VecDeque<u64>,
    warned: bool,
    next_owner: u64,
    emission_owner: Option<u64>,
}

impl Engine {
    pub fn new(_now: u64, process: Option<&str>, platform: &mut impl Platform) -> Self {
        let mut engine = Self {
            profile: Profile::Desktop,
            level: BigUint::zero(),
            units: 0,
            stopped: None,
            actions: Vec::with_capacity(7),
            consumed: [false; 7],
            activations: VecDeque::new(),
            warned: false,
            next_owner: 0,
            emission_owner: None,
        };
        engine.evaluate_profile(process, platform);
        engine
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }
    pub fn speed_level(&self) -> &BigUint {
        &self.level
    }
    pub fn adjustment_units(&self) -> i8 {
        self.units
    }
    pub fn active_count(&self) -> usize {
        self.actions.len()
    }
    pub fn scroll_direction(&self) -> Option<Direction> {
        self.scroll_index().map(|i| match &self.actions[i].kind {
            Kind::Scroll(s) => direction(s.selected),
            _ => unreachable!(),
        })
    }

    pub fn evaluate_profile(&mut self, process: Option<&str>, platform: &mut impl Platform) {
        let next = if process == Some(GAME) {
            Profile::Game
        } else {
            Profile::Desktop
        };
        if next != self.profile {
            self.profile = next;
            let name = if next == Profile::Game {
                "drg"
            } else {
                "desktop"
            };
            platform.tooltip(&format!(
                "Mouse profile: {name} ({})",
                process.unwrap_or("")
            ));
        }
    }

    pub fn next_due(&self) -> Option<u64> {
        self.actions.last().map(|a| a.due)
    }

    /// Owner of the output batch requested by the last handle/pump. None means
    /// idle wheel/navigation output, which cannot abandon a repeating action.
    pub fn emission_owner(&self) -> Option<u64> {
        self.emission_owner
    }

    /// Recheck a deferred request without restarting or advancing its phase.
    /// Already-started game outputs finish after release; scroll still requires
    /// its source. A removed generation can never emit later.
    pub fn emission_allowed(&self, owner: Option<u64>, held: Option<[bool; 5]>) -> bool {
        let Some(owner) = owner else { return true; };
        let Some(action) = self.actions.iter().find(|action| action.owner == owner) else {
            return false;
        };
        let state = Snapshot { held, modifiers: 0, window: None };
        match &action.kind {
            Kind::Scroll(scroll) => held.is_some() && state.held(scroll.selected),
            Kind::Rapid(_) | Kind::Deposit(_) | Kind::Axe(_) => true,
        }
    }

    /// A deferred native sender calls this after delivery, before the next pump.
    /// Rebase the current phase's wait on actual emission, even while paused.
    pub fn input_emitted(&mut self, now: u64, owner: Option<u64>) {
        if let Some(action) = owner.and_then(|id| self.actions.iter_mut().find(|a| a.owner == id)) {
            action.due = now.saturating_add(action.wait);
        }
    }

    /// Deferred failures belong to a generation, never to whichever action is
    /// now on top. No compensating key releases are generated.
    pub fn input_failed(&mut self, now: u64, owner: Option<u64>) {
        if let Some(index) = owner.and_then(|id| self.actions.iter().position(|a| a.owner == id)) {
            let action = self.actions.remove(index);
            if matches!(action.kind, Kind::Scroll(_)) {
                self.stopped = Some(now);
            }
        }
    }

    fn allocate_owner(&mut self) -> u64 {
        loop {
            self.next_owner = self.next_owner.wrapping_add(1);
            if !self.actions.iter().any(|a| a.owner == self.next_owner) {
                return self.next_owner;
            }
        }
    }

    /// Physical state in the snapshot already includes this event.
    pub fn handle(&mut self, now: u64, event: Event, platform: &mut impl Platform) -> bool {
        self.emission_owner = None;
        let state = platform.snapshot();
        if let Event::Button(control, false) = event {
            let captured = control_index(control).is_some_and(|i| {
                let captured = self.consumed[i];
                self.consumed[i] = false;
                captured
            });
            let side_release = self.profile == Profile::Desktop
                && state.modifiers == 0
                && matches!(control, Control::Rear | Control::Front);
            if captured || side_release {
                self.release_scroll(now, control, state);
                return true;
            }
            return false;
        }

        let matched = match event {
            Event::Wheel(dir) if self.profile == Profile::Desktop && state.modifiers == 0 => {
                if let Some(current) = self.scroll_direction() {
                    self.units += if dir == current { 1 } else { -1 };
                    if self.units == 3 {
                        self.level += 1u32;
                        self.units = 0;
                    } else if self.units == -3 {
                        if !self.level.is_zero() {
                            self.level -= 1u32;
                        }
                        self.units = 0;
                    }
                } else {
                    let _ = platform.emit(
                        Output::Wheel {
                            direction: dir,
                            power: 0,
                        },
                        false,
                    );
                }
                true
            }
            Event::Button(control, true) => {
                if self.profile == Profile::Desktop {
                    if state.modifiers != 0 {
                        false
                    } else {
                        match control {
                            Control::Rear | Control::Front => {
                                self.start_scroll(now, control, state);
                                true
                            }
                            Control::TiltLeft | Control::TiltRight => {
                                let button = if control == Control::TiltLeft {
                                    MouseButton::Back
                                } else {
                                    MouseButton::Forward
                                };
                                let _ = platform.emit(Output::Click(button), false);
                                true
                            }
                            _ => false,
                        }
                    }
                } else if state.held(Control::Front)
                    && matches!(
                        control,
                        Control::Rear | Control::Primary | Control::Secondary | Control::Middle
                    )
                {
                    let kind = match control {
                        Control::Rear => Kind::Rapid(Rapid::E),
                        Control::Primary => Kind::Rapid(Rapid::Primary),
                        Control::Secondary => Kind::Rapid(Rapid::Secondary),
                        Control::Middle => Kind::Axe(AxePhase::Cancel),
                        _ => unreachable!(),
                    };
                    self.start_game(now, kind, platform);
                    true
                } else if state.modifiers == 0 {
                    match control {
                        Control::Rear => {
                            self.start_game(now, Kind::Rapid(Rapid::Space), platform);
                            true
                        }
                        Control::Middle => {
                            self.start_game(now, Kind::Deposit(DepositPhase::ReleaseR), platform);
                            true
                        }
                        Control::Front => true,
                        _ => false,
                    }
                } else {
                    false
                }
            }
            _ => false,
        };
        if matched {
            if let Event::Button(control, true) = event
                && let Some(i) = control_index(control)
            {
                self.consumed[i] = true;
            }
            self.activation(now, platform);
        }
        matched
    }

    fn activation(&mut self, now: u64, platform: &mut impl Platform) {
        while self
            .activations
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= 1000)
        {
            self.activations.pop_front();
        }
        self.activations.push_back(now);
        let over = self.activations.len() > 500;
        if over && !self.warned {
            platform.rate_warning();
        }
        self.warned = over;
    }

    fn scroll_index(&self) -> Option<usize> {
        self.actions
            .iter()
            .position(|a| matches!(a.kind, Kind::Scroll(_)))
    }

    fn start_scroll(&mut self, now: u64, selected: Control, state: Snapshot) {
        if let Some(i) = self.scroll_index() {
            if let Kind::Scroll(scroll) = &mut self.actions[i].kind {
                scroll.selected = selected;
            }
            return;
        }
        if self
            .stopped
            .is_none_or(|stop| now.saturating_sub(stop) >= 3000)
        {
            self.level = BigUint::zero();
            self.units = 0;
        }
        let owner = self.allocate_owner();
        self.actions.push(Action {
            kind: Kind::Scroll(Scroll {
                selected,
                window: state.window,
                group: None,
            }),
            due: now.saturating_add(1),
            wait: 1,
            owner,
        });
    }

    fn release_scroll(&mut self, now: u64, control: Control, state: Snapshot) {
        let Some(i) = self.scroll_index() else {
            return;
        };
        let Kind::Scroll(scroll) = &mut self.actions[i].kind else {
            unreachable!()
        };
        if scroll.selected != control {
            return;
        }
        let other = if control == Control::Rear {
            Control::Front
        } else {
            Control::Rear
        };
        if state.held(other) {
            scroll.selected = other;
        } else {
            self.actions.remove(i);
            self.stopped = Some(now);
        }
    }

    fn start_game(&mut self, now: u64, kind: Kind, platform: &mut impl Platform) {
        if self.actions.iter().any(|a| a.kind.same_action(&kind)) {
            return;
        }
        let (output, preserve, wait) = match kind {
            Kind::Rapid(rapid) => (rapid.output(), true, 30),
            Kind::Deposit(_) => (Output::KeyDown(Key::R), false, 60),
            Kind::Axe(_) => (Output::KeyTap(Key::B), false, 150),
            Kind::Scroll(_) => unreachable!(),
        };
        if platform.emit(output, preserve).is_ok() {
            let owner = self.allocate_owner();
            self.emission_owner = Some(owner);
            self.actions.push(Action {
                kind,
                due: now.saturating_add(wait),
                wait,
                owner,
            });
        }
    }

    /// Emits at most one bounded wheel chunk or advances one game phase. A
    /// completed/failed action exposes its paused predecessor for a later pump.
    pub fn pump(&mut self, now: u64, platform: &mut impl Platform) {
        self.emission_owner = None;
        if self.next_due().is_none_or(|due| due > now) {
            return;
        }
        let mut action = self.actions.pop().expect("due action");
        self.emission_owner = Some(action.owner);
        let keep = match &mut action.kind {
            Kind::Scroll(scroll) => {
                let state = platform.snapshot();
                if state.held.is_none()
                    || !state.held(scroll.selected)
                    || scroll.window.is_none()
                    || state.window != scroll.window
                {
                    false
                } else {
                    let group = scroll.group.get_or_insert_with(|| Group {
                        power: if self.level.to_u32().is_some_and(|level| level <= 2) {
                            BigUint::zero()
                        } else {
                            &self.level - 2u32
                        },
                        completed: BigUint::zero(),
                        direction: direction(scroll.selected),
                        delay: match self.level.to_u32() {
                            Some(0) => 60,
                            Some(1) => 30,
                            _ => 15,
                        },
                    });
                    let output = Output::Wheel {
                        direction: group.direction,
                        power: group.chunk_power(),
                    };
                    if platform.emit(output, false).is_err() {
                        false
                    } else {
                        if group.advance() {
                            action.wait = group.delay;
                            action.due = now.saturating_add(group.delay);
                            scroll.group = None;
                        } else {
                            action.due = now;
                            action.wait = 0;
                        }
                        true
                    }
                }
            }
            Kind::Rapid(rapid) => {
                if rapid.held(platform.snapshot()) && platform.emit(rapid.output(), true).is_ok() {
                    action.due = now.saturating_add(30);
                    action.wait = 30;
                    true
                } else {
                    false
                }
            }
            Kind::Deposit(phase) => match phase {
                DepositPhase::ReleaseR => {
                    if platform.emit(Output::KeyUp(Key::R), false).is_err()
                        || platform
                            .emit(Output::KeyDown(Key::LeftCtrl), false)
                            .is_err()
                    {
                        false
                    } else {
                        *phase = DepositPhase::ReleaseCtrl;
                        action.due = now.saturating_add(20);
                        action.wait = 20;
                        true
                    }
                }
                DepositPhase::ReleaseCtrl => {
                    if platform.emit(Output::KeyUp(Key::LeftCtrl), false).is_err() {
                        false
                    } else {
                        *phase = DepositPhase::NextCycle;
                        action.due = now.saturating_add(20);
                        action.wait = 20;
                        true
                    }
                }
                DepositPhase::NextCycle => {
                    if platform.snapshot().held(Control::Middle)
                        && platform.emit(Output::KeyDown(Key::R), false).is_ok()
                    {
                        *phase = DepositPhase::ReleaseR;
                        action.due = now.saturating_add(60);
                        action.wait = 60;
                        true
                    } else {
                        false
                    }
                }
            },
            Kind::Axe(phase) => match phase {
                AxePhase::Cancel => {
                    if platform.emit(Output::KeyTap(Key::LeftCtrl), false).is_err() {
                        false
                    } else {
                        *phase = AxePhase::NextCycle;
                        action.due = now.saturating_add(200);
                        action.wait = 200;
                        true
                    }
                }
                AxePhase::NextCycle => {
                    let state = platform.snapshot();
                    if state.held(Control::Front)
                        && state.held(Control::Middle)
                        && platform.emit(Output::KeyTap(Key::B), false).is_ok()
                    {
                        *phase = AxePhase::Cancel;
                        action.due = now.saturating_add(150);
                        action.wait = 150;
                        true
                    } else {
                        false
                    }
                }
            },
        };
        if keep {
            self.actions.push(action);
        } else {
            self.emission_owner = None;
            if matches!(action.kind, Kind::Scroll(_)) {
                self.stopped = Some(now);
            }
        }
    }
}

fn direction(control: Control) -> Direction {
    if control == Control::Rear {
        Direction::Down
    } else {
        Direction::Up
    }
}

fn control_index(control: Control) -> Option<usize> {
    match control {
        Control::TiltLeft => Some(5),
        Control::TiltRight => Some(6),
        _ => control.index(),
    }
}
