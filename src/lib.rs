//! Clean-room mouse behavior engine and Windows session adapter.

pub mod engine;
#[cfg(windows)]
pub mod native;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    Rear,
    Front,
    Primary,
    Secondary,
    Middle,
    TiltLeft,
    TiltRight,
    Other,
}
impl Control {
    pub fn index(self) -> Option<usize> {
        match self {
            Self::Rear => Some(0),
            Self::Front => Some(1),
            Self::Primary => Some(2),
            Self::Secondary => Some(3),
            Self::Middle => Some(4),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Up,
    Down,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Button(Control, bool),
    Wheel(Direction),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Space,
    E,
    R,
    LeftCtrl,
    B,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Primary,
    Secondary,
    Back,
    Forward,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Output {
    KeyTap(Key),
    KeyDown(Key),
    KeyUp(Key),
    Click(MouseButton),
    /// Exact bounded chunk: 2^power vertical notches (power <= 8).
    Wheel {
        direction: Direction,
        power: u32,
    },
}
#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    /// Rear, front, primary, secondary, middle. None denotes input-query failure.
    pub held: Option<[bool; 5]>,
    /// Bitset: Ctrl=1, Shift=2, Alt=4, Windows=8.
    pub modifiers: u8,
    pub window: Option<u64>,
}
impl Snapshot {
    pub fn held(self, c: Control) -> bool {
        c.index()
            .and_then(|i| self.held.map(|h| h[i]))
            .unwrap_or(false)
    }
}
/// Adapter operations are synchronous and bounded. The engine emits exact
/// wheel groups as cooperative chunks; adapters must not truncate a chunk.
pub trait Platform {
    fn snapshot(&mut self) -> Snapshot;
    fn emit(&mut self, output: Output, preserve_modifiers: bool) -> Result<(), InputError>;
    fn tooltip(&mut self, text: &str);
    fn rate_warning(&mut self);
}
#[derive(Clone, Copy, Debug)]
pub struct InputError;
