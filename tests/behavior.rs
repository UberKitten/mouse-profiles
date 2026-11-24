//! Deterministic production-engine checks against the clean behavior spec.
//! RecordingPlatform proves engine requests only, not Windows/device delivery,
//! application effects, process replacement, or foreground/native containment.
use mouse_profiles::engine::{Engine, Profile};
use mouse_profiles::{
    Control, Direction, Event, InputError, Key, MouseButton, Output, Platform, Snapshot,
};
use num_bigint::BigUint;

const GAME: &str = "FSD-Win64-Shipping.exe";

struct RecordingPlatform {
    now: u64,
    state: Snapshot,
    output: Vec<(u64, Output, bool)>,
    tooltips: Vec<String>,
    warnings: usize,
    attempts: usize,
    fail_at: Option<usize>,
}
impl Platform for RecordingPlatform {
    fn snapshot(&mut self) -> Snapshot {
        self.state
    }
    fn emit(&mut self, output: Output, preserve: bool) -> Result<(), InputError> {
        self.attempts += 1;
        if self.fail_at == Some(self.attempts) {
            return Err(InputError);
        }
        self.output.push((self.now, output, preserve));
        Ok(())
    }
    fn tooltip(&mut self, text: &str) {
        self.tooltips.push(text.to_owned());
    }
    fn rate_warning(&mut self) {
        self.warnings += 1;
    }
}
struct Rig {
    engine: Engine,
    platform: RecordingPlatform,
}
impl Rig {
    fn new(process: Option<&str>) -> Self {
        let mut platform = RecordingPlatform {
            now: 0,
            state: Snapshot {
                held: Some([false; 5]),
                modifiers: 0,
                window: Some(10),
            },
            output: Vec::new(),
            tooltips: Vec::new(),
            warnings: 0,
            attempts: 0,
            fail_at: None,
        };
        let engine = Engine::new(0, process, &mut platform);
        Self { engine, platform }
    }
    fn desktop() -> Self {
        Self::new(Some("editor.exe"))
    }
    fn game() -> Self {
        Self::new(Some(GAME))
    }
    fn button(&mut self, now: u64, control: Control, down: bool) -> bool {
        self.platform.now = now;
        if let Some(index) = control.index()
            && let Some(held) = self.platform.state.held.as_mut()
        {
            held[index] = down;
        }
        self.engine
            .handle(now, Event::Button(control, down), &mut self.platform)
    }
    fn wheel(&mut self, now: u64, direction: Direction) -> bool {
        self.platform.now = now;
        self.engine
            .handle(now, Event::Wheel(direction), &mut self.platform)
    }
    fn pump(&mut self, now: u64) {
        self.platform.now = now;
        self.engine.pump(now, &mut self.platform);
    }
    fn select(&mut self, process: Option<&str>) {
        self.engine.evaluate_profile(process, &mut self.platform);
    }
    fn accelerate(&mut self, now: u64, direction: Direction, levels: u32) {
        for _ in 0..levels * 3 {
            assert!(self.wheel(now, direction));
        }
    }
    fn level(&self) -> BigUint {
        self.engine.speed_level().clone()
    }
    fn outputs(&self) -> Vec<Output> {
        self.platform
            .output
            .iter()
            .map(|(_, o, _)| o.clone())
            .collect()
    }
    fn fail_next(&mut self) {
        self.platform.fail_at = Some(self.platform.attempts + 1);
    }
}

#[test]
fn deferred_scroll_requires_live_source_and_generation() {
    let mut rig = Rig::desktop();
    rig.button(0, Control::Rear, true);
    rig.pump(100);
    let owner = rig.engine.emission_owner().expect("scroll request");
    assert!(rig.engine.emission_allowed(Some(owner), rig.platform.state.held));
    assert!(!rig.engine.emission_allowed(Some(owner), Some([false; 5])));
    rig.button(101, Control::Rear, false);
    assert!(!rig.engine.emission_allowed(Some(owner), rig.platform.state.held));
}

#[test]
fn deferred_started_rapid_tap_finishes_then_released_repeat_stops() {
    let mut rig = Rig::game();
    rig.button(0, Control::Rear, true);
    let owner = rig.engine.emission_owner().expect("rapid request");
    assert!(rig.engine.emission_allowed(Some(owner), rig.platform.state.held));
    rig.button(1, Control::Rear, false);
    assert!(rig.engine.emission_allowed(Some(owner), rig.platform.state.held));
    rig.pump(30);
    assert!(!rig.engine.emission_allowed(Some(owner), rig.platform.state.held));
}
fn wheel(direction: Direction, power: u32) -> Output {
    Output::Wheel { direction, power }
}

#[test]
fn s01_physical_event_equivalence_and_unconverted_buttons() {
    for _origin in ["configured mouse", "keyboard"] {
        let mut r = Rig::desktop();
        assert!(!r.button(0, Control::Other, true));
        assert!(r.button(0, Control::Rear, true));
        r.pump(1);
        assert_eq!(r.outputs(), [wheel(Direction::Down, 0)]);
    }
}
#[test]
fn s02_initial_selection() {
    assert_eq!(Rig::game().engine.profile(), Profile::Game);
    for process in [None, Some("editor.exe")] {
        assert_eq!(Rig::new(process).engine.profile(), Profile::Desktop);
    }
}
#[test]
fn s03_exact_case_sensitive_process_match_only() {
    for process in [
        "fsd-win64-shipping.exe",
        "FSD-Win64-Shipping.EXE",
        "launcher.exe",
    ] {
        assert_eq!(Rig::new(Some(process)).engine.profile(), Profile::Desktop);
    }
    let mut r = Rig::game();
    r.platform.state.window = Some(20);
    r.select(Some(GAME));
    assert_eq!(r.engine.profile(), Profile::Game);
}
#[test]
fn s04_selection_changes_only_on_explicit_evaluation() {
    let mut r = Rig::desktop();
    r.platform.state.window = Some(20);
    r.button(100, Control::Rear, true);
    assert!(r.outputs().is_empty());
    assert_eq!(r.engine.scroll_direction(), Some(Direction::Down));
    r.button(101, Control::Rear, false);
    r.select(Some(GAME));
    r.button(500, Control::Rear, true);
    assert_eq!(r.outputs(), [Output::KeyTap(Key::Space)]);
    r.select(Some("editor.exe"));
    r.pump(530);
    assert_eq!(r.outputs().len(), 2);
}
#[test]
fn s05_tooltip_transitions_not_general_process_refresh() {
    let mut r = Rig::desktop();
    assert!(r.platform.tooltips.is_empty());
    r.select(Some("another.exe"));
    assert!(r.platform.tooltips.is_empty());
    r.select(Some(GAME));
    r.select(Some(GAME));
    r.select(Some("notes.exe"));
    r.select(Some("later.exe"));
    r.select(Some(GAME));
    r.select(None);
    assert_eq!(
        r.platform.tooltips,
        [
            "Mouse profile: drg (FSD-Win64-Shipping.exe)",
            "Mouse profile: desktop (notes.exe)",
            "Mouse profile: drg (FSD-Win64-Shipping.exe)",
            "Mouse profile: desktop ()",
        ]
    );
    assert_eq!(Rig::game().platform.tooltips.len(), 1);
}
fn side_hold(control: Control, direction: Direction) {
    let mut r = Rig::desktop();
    assert!(r.button(0, control, true));
    assert_eq!(r.engine.next_due(), Some(1));
    r.pump(0);
    assert!(r.outputs().is_empty());
    r.pump(1);
    assert_eq!(r.engine.next_due(), Some(61));
    r.pump(60);
    assert_eq!(r.outputs(), [wheel(direction, 0)]);
    r.pump(61);
    assert_eq!(r.outputs(), [wheel(direction, 0), wheel(direction, 0)]);
    assert!(r.button(62, control, false));
    r.pump(121);
    assert_eq!(r.outputs().len(), 2);
}
#[test]
fn s06_rear_hold() {
    side_hold(Control::Rear, Direction::Down);
}
#[test]
fn s07_front_hold() {
    side_hold(Control::Front, Direction::Up);
}
#[test]
fn s08_release_before_first_service_owes_nothing() {
    for control in [Control::Rear, Control::Front] {
        let mut r = Rig::desktop();
        r.button(0, control, true);
        r.button(0, control, false);
        r.pump(100);
        assert!(r.outputs().is_empty());
        assert_eq!(r.engine.next_due(), None);
    }
}
#[test]
fn s09_idle_wheel_is_one_replacement_notch_per_event() {
    let mut r = Rig::desktop();
    // Event deliberately has no magnitude: the native adapter normalizes each
    // incoming event, including a partial/coalesced delta, to this interface.
    assert!(r.wheel(0, Direction::Up));
    assert!(r.wheel(1, Direction::Down));
    assert_eq!(
        r.outputs(),
        [wheel(Direction::Up, 0), wheel(Direction::Down, 0)]
    );
    assert!(r.platform.output.iter().all(|(_, _, preserve)| !preserve));
}
#[test]
fn s10_acceleration_levels_and_existing_deadline() {
    for (control, dir) in [
        (Control::Rear, Direction::Down),
        (Control::Front, Direction::Up),
    ] {
        let mut r = Rig::desktop();
        r.button(0, control, true);
        r.pump(1);
        r.wheel(2, dir);
        r.wheel(3, dir);
        assert_eq!(r.level(), BigUint::from(0u32));
        assert_eq!(r.outputs().len(), 1);
        r.wheel(4, dir);
        assert_eq!(r.engine.next_due(), Some(61));
        r.pump(61);
        assert_eq!(r.engine.next_due(), Some(91));
        for (level, power, due) in [(2, 0, 106), (3, 1, 121), (4, 2, 136)] {
            let pending = r.engine.next_due().unwrap();
            r.accelerate(pending - 1, dir, 1);
            r.pump(pending);
            assert_eq!(r.level(), BigUint::from(level as u32));
            assert_eq!(r.outputs().last(), Some(&wheel(dir, power)));
            assert_eq!(r.engine.next_due(), Some(due));
        }
    }
}
#[test]
fn s11_deceleration_and_zero_floor_clear_units() {
    for (control, dir, opposite) in [
        (Control::Rear, Direction::Down, Direction::Up),
        (Control::Front, Direction::Up, Direction::Down),
    ] {
        let mut r = Rig::desktop();
        r.button(0, control, true);
        r.accelerate(0, dir, 2);
        for expected in [1u32, 0, 0] {
            r.accelerate(0, opposite, 1);
            assert_eq!(r.level(), BigUint::from(expected));
            assert_eq!(r.engine.adjustment_units(), 0);
        }
        assert!(r.outputs().is_empty());
    }
}
#[test]
fn s12_net_units_cancel_before_threshold() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    for direction in [
        Direction::Down,
        Direction::Down,
        Direction::Up,
        Direction::Down,
    ] {
        r.wheel(0, direction);
    }
    assert_eq!(r.engine.adjustment_units(), 2);
    assert_eq!(r.level(), BigUint::from(0u32));
    r.wheel(0, Direction::Down);
    assert_eq!(r.level(), BigUint::from(1u32));
    assert_eq!(r.engine.adjustment_units(), 0);
}
#[test]
fn s13_direction_swap_preserves_level_units_and_deadline() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.accelerate(0, Direction::Down, 2);
    r.wheel(0, Direction::Down);
    r.wheel(0, Direction::Down);
    r.pump(1);
    r.button(2, Control::Front, true);
    assert_eq!(r.engine.next_due(), Some(16));
    assert_eq!(r.engine.adjustment_units(), 2);
    r.wheel(3, Direction::Up);
    r.pump(16);
    assert_eq!(r.level(), BigUint::from(3u32));
    assert_eq!(
        r.outputs(),
        [wheel(Direction::Down, 0), wheel(Direction::Up, 1)]
    );
}
#[test]
fn s14_selected_release_falls_back_and_final_release_stops() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.button(0, Control::Front, true);
    r.pump(1);
    r.button(2, Control::Front, false);
    assert_eq!(r.engine.next_due(), Some(61));
    r.pump(61);
    r.button(62, Control::Rear, false);
    assert_eq!(
        r.outputs(),
        [wheel(Direction::Up, 0), wheel(Direction::Down, 0)]
    );
    assert_eq!(r.engine.next_due(), None);
}
#[test]
fn s15_nonselected_release_is_symmetric_noop() {
    for (first, second, dir) in [
        (Control::Rear, Control::Front, Direction::Up),
        (Control::Front, Control::Rear, Direction::Down),
    ] {
        let mut r = Rig::desktop();
        r.button(0, first, true);
        r.button(0, second, true);
        r.button(0, first, false);
        r.pump(1);
        assert_eq!(r.outputs(), [wheel(dir, 0)]);
    }
}
#[test]
fn s16_repeated_press_selects_without_duplicate_or_reschedule() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.button(0, Control::Front, true);
    for _ in 0..5 {
        r.button(0, Control::Rear, true);
    }
    assert_eq!(r.engine.active_count(), 1);
    assert_eq!(r.engine.next_due(), Some(1));
    r.pump(1);
    assert_eq!(r.outputs(), [wheel(Direction::Down, 0)]);
}
fn remembered() -> Rig {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.accelerate(0, Direction::Down, 2);
    r.wheel(0, Direction::Down);
    r.wheel(0, Direction::Down);
    r.button(10, Control::Rear, false);
    r
}
#[test]
fn s17_memory_at_2999_ms() {
    let mut r = remembered();
    r.button(3009, Control::Front, true);
    assert_eq!(r.level(), BigUint::from(2u32));
    assert_eq!(r.engine.adjustment_units(), 2);
    r.wheel(3009, Direction::Up);
    assert_eq!(r.level(), BigUint::from(3u32));
}
#[test]
fn s18_memory_exact_3000_boundary_and_long_continuous_hold() {
    for start in [3010, 3011, 9000] {
        let mut r = remembered();
        r.button(start, Control::Front, true);
        assert_eq!(r.level(), BigUint::from(0u32));
        assert_eq!(r.engine.adjustment_units(), 0);
    }
    let mut r = remembered();
    r.button(11, Control::Rear, true);
    r.button(10000, Control::Front, true);
    assert_eq!(r.level(), BigUint::from(2u32));
    assert_eq!(r.engine.adjustment_units(), 2);
}
#[test]
fn s19_window_change_stops_no_automatic_focus_resume() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.accelerate(0, Direction::Down, 2);
    r.pump(1);
    r.platform.state.window = Some(11);
    r.pump(16);
    assert_eq!(r.engine.active_count(), 0);
    r.platform.state.window = Some(10);
    r.pump(100);
    assert_eq!(r.outputs().len(), 1);
    r.button(101, Control::Rear, true);
    assert_eq!(r.level(), BigUint::from(2u32));
}
#[test]
fn s20_same_window_and_unobserved_focus_round_trip_continue() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.pump(1);
    r.platform.state.window = Some(11);
    r.platform.state.window = Some(10);
    r.pump(61);
    r.pump(121);
    assert_eq!(r.outputs().len(), 3);
}
#[test]
fn s21_defensive_lost_release_has_no_fallback() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.button(0, Control::Front, true);
    r.platform.state.held.as_mut().unwrap()[1] = false;
    r.pump(1);
    assert_eq!(r.engine.scroll_direction(), None);
    assert!(r.outputs().is_empty());
    r.pump(100);
    assert_eq!(r.engine.active_count(), 0);
}
#[test]
fn s22_all_standard_modifiers_bypass_standalone_mappings() {
    for modifier in [1, 2, 4, 8] {
        let mut r = Rig::desktop();
        r.platform.state.modifiers = modifier;
        for control in [
            Control::Rear,
            Control::Front,
            Control::TiltLeft,
            Control::TiltRight,
        ] {
            assert!(!r.button(0, control, true));
            assert!(!r.button(0, control, false));
        }
        for dir in [Direction::Up, Direction::Down] {
            assert!(!r.wheel(0, dir));
        }
        assert!(r.outputs().is_empty());
        r.platform.state.modifiers = 0;
        r.button(0, Control::Rear, true);
        r.platform.state.modifiers = modifier;
        assert!(!r.wheel(0, Direction::Down));
        assert_eq!(r.engine.adjustment_units(), 0);
        assert!(r.button(1, Control::Rear, false)); // captured release, even with modifier now held
    }
}
#[test]
fn s23_tilt_complete_clicks_and_releases_consumed() {
    let mut r = Rig::desktop();
    for control in [Control::TiltLeft, Control::TiltRight] {
        assert!(r.button(0, control, true));
        assert!(r.button(1, control, true));
        assert!(r.button(2, control, false));
    }
    assert_eq!(
        r.outputs(),
        [
            Output::Click(MouseButton::Back),
            Output::Click(MouseButton::Back),
            Output::Click(MouseButton::Forward),
            Output::Click(MouseButton::Forward)
        ]
    );
    assert!(r.platform.output.iter().all(|(_, _, preserve)| !preserve));
}
#[test]
fn s24_unmapped_ordinary_controls_and_native_back_forward() {
    let mut r = Rig::desktop();
    for control in [
        Control::Primary,
        Control::Secondary,
        Control::Middle,
        Control::Other,
    ] {
        assert!(!r.button(0, control, true));
        assert!(!r.button(0, control, false));
    }
    r.select(Some(GAME));
    for control in [Control::Primary, Control::Secondary, Control::Other] {
        assert!(!r.button(0, control, true));
        assert!(!r.button(0, control, false));
    }
    assert!(r.outputs().is_empty());
}
#[test]
fn s25_game_wheel_and_tilts_pass_through() {
    let mut r = Rig::game();
    for direction in [Direction::Down, Direction::Up] {
        assert!(!r.wheel(0, direction));
    }
    for control in [Control::TiltLeft, Control::TiltRight] {
        assert!(!r.button(0, control, true));
        assert!(!r.button(0, control, false));
    }
    assert!(r.outputs().is_empty());
}
#[test]
fn s26_space_immediate_taps_exact_wait_and_release() {
    let mut r = Rig::game();
    assert!(r.button(0, Control::Rear, true));
    r.pump(29);
    assert_eq!(r.outputs(), [Output::KeyTap(Key::Space)]);
    r.pump(30);
    assert_eq!(
        r.outputs(),
        [Output::KeyTap(Key::Space), Output::KeyTap(Key::Space)]
    );
    assert!(r.button(31, Control::Rear, false));
    r.pump(60);
    assert_eq!(r.engine.active_count(), 0);
    assert_eq!(r.outputs().len(), 2);
}
#[test]
fn s27_game_front_alone_consumes_without_output() {
    let mut r = Rig::game();
    assert!(r.button(0, Control::Front, true));
    r.pump(1000);
    assert!(r.button(1001, Control::Front, false));
    assert!(r.outputs().is_empty());
    assert_eq!(r.engine.active_count(), 0);
}
fn rapid_click(control: Control, output: MouseButton, release: Control) {
    let mut r = Rig::game();
    r.button(0, Control::Front, true);
    assert!(r.button(0, control, true));
    r.pump(30);
    assert!(r.button(31, release, false));
    r.pump(60);
    assert_eq!(r.outputs(), [Output::Click(output), Output::Click(output)]);
    assert_eq!(r.engine.active_count(), 0);
}
#[test]
fn s28_primary_rapid_stops_on_either_control() {
    for release in [Control::Primary, Control::Front] {
        rapid_click(Control::Primary, MouseButton::Primary, release);
    }
}
#[test]
fn s29_secondary_rapid_stops_on_either_control() {
    for release in [Control::Secondary, Control::Front] {
        rapid_click(Control::Secondary, MouseButton::Secondary, release);
    }
}
#[test]
fn s30_e_precedence_and_no_space_fallback() {
    for release in [Control::Rear, Control::Front] {
        let mut r = Rig::game();
        r.button(0, Control::Front, true);
        r.button(0, Control::Rear, true);
        r.pump(30);
        r.button(31, release, false);
        r.pump(60);
        assert_eq!(
            r.outputs(),
            [Output::KeyTap(Key::E), Output::KeyTap(Key::E)]
        );
        assert_eq!(r.engine.active_count(), 0);
    }
}
#[test]
fn s31_all_rapid_chords_wildcard_and_preserve_modifiers() {
    for modifier in [1, 2, 4, 8] {
        for (control, expected) in [
            (Control::Rear, Output::KeyTap(Key::E)),
            (Control::Primary, Output::Click(MouseButton::Primary)),
            (Control::Secondary, Output::Click(MouseButton::Secondary)),
        ] {
            let mut r = Rig::game();
            r.platform.state.modifiers = modifier;
            r.button(0, Control::Front, true);
            assert!(r.button(0, control, true));
            r.pump(30);
            assert_eq!(r.outputs(), [expected.clone(), expected]);
            assert!(r.platform.output.iter().all(|(_, _, preserve)| *preserve));
        }
    }
}
#[test]
fn s32_modifier_added_during_space_is_preserved_but_initial_bypasses() {
    let mut r = Rig::game();
    r.platform.state.modifiers = 1;
    assert!(!r.button(0, Control::Rear, true));
    r.platform.state.modifiers = 0;
    r.button(0, Control::Rear, true);
    r.platform.state.modifiers = 1;
    r.pump(30);
    assert_eq!(
        r.outputs(),
        [Output::KeyTap(Key::Space), Output::KeyTap(Key::Space)]
    );
    assert!(r.platform.output.iter().all(|(_, _, preserve)| *preserve));
}
#[test]
fn s33_deposit_phases_exact_boundaries() {
    let mut r = Rig::game();
    assert!(r.button(0, Control::Middle, true));
    r.pump(59);
    assert_eq!(r.outputs(), [Output::KeyDown(Key::R)]);
    r.pump(60);
    r.pump(79);
    assert_eq!(r.outputs().len(), 3);
    r.pump(80);
    r.pump(99);
    assert_eq!(r.outputs().len(), 4);
    r.pump(100);
    assert_eq!(
        r.platform.output,
        [
            (0, Output::KeyDown(Key::R), false),
            (60, Output::KeyUp(Key::R), false),
            (60, Output::KeyDown(Key::LeftCtrl), false),
            (80, Output::KeyUp(Key::LeftCtrl), false),
            (100, Output::KeyDown(Key::R), false),
        ]
    );
}
#[test]
fn s34_deposit_release_does_not_cut_cycle() {
    for release_at in [10, 70] {
        let mut r = Rig::game();
        r.button(0, Control::Middle, true);
        if release_at >= 60 {
            r.pump(60);
        }
        assert!(r.button(release_at, Control::Middle, false));
        if release_at < 60 {
            r.pump(60);
        }
        r.pump(80);
        r.pump(100);
        assert_eq!(
            r.outputs(),
            [
                Output::KeyDown(Key::R),
                Output::KeyUp(Key::R),
                Output::KeyDown(Key::LeftCtrl),
                Output::KeyUp(Key::LeftCtrl)
            ]
        );
        assert_eq!(r.engine.active_count(), 0);
    }
}
#[test]
fn s35_axe_precedence_and_exact_cycle() {
    let mut r = Rig::game();
    r.button(0, Control::Front, true);
    assert!(r.button(0, Control::Middle, true));
    r.pump(149);
    assert_eq!(r.outputs(), [Output::KeyTap(Key::B)]);
    r.pump(150);
    r.pump(349);
    assert_eq!(r.outputs().len(), 2);
    r.pump(350);
    assert_eq!(
        r.platform.output,
        [
            (0, Output::KeyTap(Key::B), false),
            (150, Output::KeyTap(Key::LeftCtrl), false),
            (350, Output::KeyTap(Key::B), false)
        ]
    );
}
#[test]
fn s36_axe_release_still_cancels_and_completes_gap() {
    for control in [Control::Front, Control::Middle] {
        let mut r = Rig::game();
        r.button(0, Control::Front, true);
        r.button(0, Control::Middle, true);
        r.button(10, control, false);
        r.pump(150);
        assert_eq!(r.engine.next_due(), Some(350));
        r.pump(350);
        assert_eq!(
            r.outputs(),
            [Output::KeyTap(Key::B), Output::KeyTap(Key::LeftCtrl)]
        );
        assert_eq!(r.engine.active_count(), 0);
    }
}
#[test]
fn s37_middle_standalone_modifier_bypass_chord_nonpreserving() {
    let mut r = Rig::game();
    r.platform.state.modifiers = 1;
    assert!(!r.button(0, Control::Middle, true));
    r.button(0, Control::Front, true);
    assert!(r.button(0, Control::Middle, true));
    r.pump(150);
    assert_eq!(
        r.outputs(),
        [Output::KeyTap(Key::B), Output::KeyTap(Key::LeftCtrl)]
    );
    assert!(r.platform.output.iter().all(|(_, _, preserve)| !preserve));
}
#[test]
fn s38_chord_order_requires_new_second_control_activation() {
    let mut r = Rig::game();
    r.button(0, Control::Middle, true);
    r.button(10, Control::Front, true);
    assert_eq!(r.outputs(), [Output::KeyDown(Key::R)]);
    assert_eq!(r.engine.active_count(), 1);
    let mut r = Rig::game();
    assert!(!r.button(0, Control::Primary, true));
    r.button(10, Control::Front, true);
    assert!(r.outputs().is_empty());
    r.button(11, Control::Primary, true);
    assert_eq!(r.outputs(), [Output::Click(MouseButton::Primary)]);
    let mut r = Rig::game();
    r.button(0, Control::Rear, true);
    r.button(10, Control::Front, true);
    assert_eq!(r.outputs(), [Output::KeyTap(Key::Space)]);
    r.button(11, Control::Rear, true);
    assert_eq!(
        r.outputs(),
        [Output::KeyTap(Key::Space), Output::KeyTap(Key::E)]
    );
}
#[test]
fn s39_new_action_pauses_then_resumes_original_absolute_deadline() {
    let mut r = Rig::game();
    r.button(0, Control::Rear, true);
    r.button(10, Control::Front, true);
    r.button(10, Control::Primary, true);
    r.pump(30); // original Space deadline must not run through primary
    assert_eq!(r.outputs().len(), 2);
    r.button(31, Control::Primary, false);
    r.pump(40); // pop primary only
    assert_eq!(r.engine.next_due(), Some(30));
    assert_eq!(r.outputs().len(), 2);
    r.pump(40); // overdue Space resumes; its hold does not require Front up
    assert_eq!(
        r.platform.output.last(),
        Some(&(40, Output::KeyTap(Key::Space), true))
    );
    assert_eq!(r.engine.next_due(), Some(70));
}
#[test]
fn s40_interrupted_deposit_completes_released_source_cycle() {
    let mut r = Rig::game();
    r.button(0, Control::Middle, true);
    r.button(10, Control::Rear, true);
    r.button(20, Control::Middle, false);
    r.pump(40);
    r.button(41, Control::Rear, false);
    r.pump(70);
    assert_eq!(r.engine.next_due(), Some(60));
    r.pump(70);
    assert_eq!(r.engine.next_due(), Some(90));
    r.pump(90);
    r.pump(110);
    assert_eq!(
        r.outputs(),
        [
            Output::KeyDown(Key::R),
            Output::KeyTap(Key::Space),
            Output::KeyTap(Key::Space),
            Output::KeyUp(Key::R),
            Output::KeyDown(Key::LeftCtrl),
            Output::KeyUp(Key::LeftCtrl)
        ]
    );
    assert_eq!(r.engine.active_count(), 0);
}
#[test]
fn s41_same_running_action_never_duplicates_even_when_paused() {
    let mut r = Rig::game();
    r.button(0, Control::Rear, true);
    for _ in 0..10 {
        r.button(1, Control::Rear, true);
    }
    assert_eq!(r.outputs().len(), 1);
    r.button(2, Control::Front, true);
    r.button(2, Control::Primary, true);
    r.button(3, Control::Front, false);
    for _ in 0..10 {
        r.button(4, Control::Rear, true);
    }
    assert_eq!(r.engine.active_count(), 2);
    assert_eq!(r.outputs().len(), 2);
    r.button(5, Control::Rear, false);
    r.button(5, Control::Primary, false);
    r.pump(32);
    r.pump(32);
    assert_eq!(r.engine.active_count(), 0);
    r.button(33, Control::Rear, true);
    assert_eq!(r.outputs().len(), 3);
}
#[test]
fn s42_all_game_actions_continue_after_focus_and_selection_change() {
    for (control, front, due, expected) in [
        (Control::Rear, false, 30, Output::KeyTap(Key::Space)),
        (Control::Rear, true, 30, Output::KeyTap(Key::E)),
        (
            Control::Primary,
            true,
            30,
            Output::Click(MouseButton::Primary),
        ),
        (
            Control::Secondary,
            true,
            30,
            Output::Click(MouseButton::Secondary),
        ),
        (Control::Middle, false, 60, Output::KeyDown(Key::LeftCtrl)),
        (Control::Middle, true, 150, Output::KeyTap(Key::LeftCtrl)),
    ] {
        let mut r = Rig::game();
        if front {
            r.button(0, Control::Front, true);
        }
        r.button(0, control, true);
        r.platform.state.window = Some(999);
        r.select(Some("editor.exe"));
        r.pump(due);
        assert_eq!(r.outputs().last(), Some(&expected));
        assert_eq!(r.engine.active_count(), 1);
    }
}
#[test]
fn s43_memory_survives_application_selection() {
    for (start, expected) in [(3009, 2u32), (3010, 0u32)] {
        let mut r = remembered();
        r.select(Some(GAME));
        r.select(Some("editor.exe"));
        r.button(start, Control::Front, true);
        assert_eq!(r.level(), BigUint::from(expected));
        assert_eq!(
            r.engine.adjustment_units(),
            if expected == 2 { 2 } else { 0 }
        );
    }
}
#[test]
fn s44_scroll_failures_start_retention_and_new_press_recovers() {
    for failure in ["window", "input", "output", "initial-window"] {
        let mut r = Rig::desktop();
        if failure == "initial-window" {
            r.platform.state.window = None;
        }
        r.button(0, Control::Rear, true);
        r.accelerate(0, Direction::Down, 2);
        match failure {
            "window" => r.platform.state.window = None,
            "input" => r.platform.state.held = None,
            "output" => r.fail_next(),
            _ => (),
        }
        r.pump(1);
        assert_eq!(r.engine.active_count(), 0);
        assert!(r.outputs().is_empty());
        r.platform.state.window = Some(10);
        r.platform.state.held = Some([false; 5]);
        r.button(3000, Control::Rear, true); // 2999 after defensive stop
        assert_eq!(r.level(), BigUint::from(2u32));
        r.pump(3001);
        assert_eq!(r.outputs(), [wheel(Direction::Down, 0)]);
    }
}
#[test]
fn s45_game_emission_failures_abandon_without_compensating_releases() {
    for failure in 1..=5 {
        let mut r = Rig::game();
        r.platform.fail_at = Some(failure);
        r.button(0, Control::Middle, true);
        for now in [60, 80, 100] {
            r.pump(now);
        }
        assert_eq!(r.engine.active_count(), 0);
        assert_eq!(r.platform.output.len(), failure - 1);
        assert_eq!(r.platform.attempts, failure);
        assert!(r.platform.warnings == 0);
    }
    for (control, front, due) in [(Control::Rear, false, 30), (Control::Middle, true, 150)] {
        let mut r = Rig::game();
        if front {
            r.button(0, Control::Front, true);
        }
        r.button(0, control, true);
        r.fail_next();
        r.pump(due);
        assert_eq!(r.engine.active_count(), 0);
        assert_eq!(r.outputs().len(), 1);
    }
}
#[test]
fn s46_new_engine_has_fresh_transient_state() {
    let old = remembered();
    assert_eq!(old.level(), BigUint::from(2u32));
    let fresh = Rig::game();
    assert_eq!(fresh.level(), BigUint::from(0u32));
    assert_eq!(fresh.engine.adjustment_units(), 0);
    assert_eq!(fresh.engine.active_count(), 0);
    assert_eq!(fresh.engine.profile(), Profile::Game);
    // Same-session process replacement is a native adapter acceptance check.
}
#[test]
fn s47_rate_warning_counts_triggers_not_generated_outputs() {
    let mut r = Rig::desktop();
    for _ in 0..500 {
        r.button(0, Control::TiltLeft, true);
    }
    assert_eq!(r.platform.warnings, 0);
    r.button(999, Control::TiltLeft, true);
    assert_eq!(r.platform.warnings, 1);
    for _ in 0..100 {
        r.button(999, Control::TiltLeft, true);
    }
    assert_eq!(r.platform.warnings, 1);
    r.button(2000, Control::TiltLeft, true);
    for _ in 0..500 {
        r.button(2000, Control::TiltLeft, true);
    }
    assert_eq!(r.platform.warnings, 2);
    let mut r = Rig::desktop();
    for _ in 0..500 {
        r.button(0, Control::TiltLeft, true);
    }
    r.button(1000, Control::TiltLeft, true);
    assert_eq!(r.platform.warnings, 0); // exact 1000ms is outside the interval
    let mut r = Rig::game();
    r.button(0, Control::Rear, true);
    for now in (30..=18000).step_by(30) {
        r.pump(now);
    }
    assert_eq!(r.outputs().len(), 601);
    assert_eq!(r.platform.warnings, 0);
}
#[test]
fn s48_no_latch_extra_positioning_or_periodic_recovery() {
    let mut r = Rig::desktop();
    for now in [0, 10, 20] {
        r.button(now, Control::TiltLeft, true);
        r.button(now, Control::TiltLeft, false);
    }
    r.pump(1_000_000);
    assert_eq!(
        r.outputs(),
        [
            Output::Click(MouseButton::Back),
            Output::Click(MouseButton::Back),
            Output::Click(MouseButton::Back)
        ]
    );
    assert_eq!(r.engine.next_due(), None);
    assert_eq!(r.engine.active_count(), 0);
}

#[test]
fn bounded_native_chunk_boundary_and_group_delay() {
    for (level, power, chunks) in [(9, 7, 1), (10, 8, 1), (11, 8, 2), (12, 8, 4)] {
        let mut r = Rig::desktop();
        r.button(0, Control::Rear, true);
        r.accelerate(0, Direction::Down, level);
        for chunk in 0..chunks {
            r.pump(1);
            assert_eq!(r.outputs().len(), chunk + 1);
            assert_eq!(r.outputs().last(), Some(&wheel(Direction::Down, power)));
            assert_eq!(
                r.engine.next_due(),
                Some(if chunk + 1 == chunks { 16 } else { 1 })
            );
        }
        r.pump(15);
        assert_eq!(r.outputs().len(), chunks);
    }
}
#[test]
fn symbolic_huge_group_is_cooperative_and_interruptible() {
    for failure in ["release", "lost-release", "window", "query", "output"] {
        let mut r = Rig::desktop();
        r.button(0, Control::Rear, true);
        r.accelerate(0, Direction::Down, 1024);
        assert_eq!(r.level(), BigUint::from(1024u32));
        r.pump(1);
        r.pump(1);
        assert_eq!(
            r.outputs(),
            [wheel(Direction::Down, 8), wheel(Direction::Down, 8)]
        );
        assert_eq!(r.engine.next_due(), Some(1));
        match failure {
            "release" => {
                r.button(2, Control::Rear, false);
            }
            "lost-release" => r.platform.state.held.as_mut().unwrap()[0] = false,
            "window" => r.platform.state.window = Some(20),
            "query" => r.platform.state.held = None,
            "output" => r.fail_next(),
            _ => unreachable!(),
        }
        r.pump(2);
        assert_eq!(r.outputs().len(), 2);
        assert_eq!(r.engine.active_count(), 0);
    }
}
#[test]
fn chunked_group_keeps_original_direction_and_speed_until_next_group() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.accelerate(0, Direction::Down, 11);
    r.pump(1);
    r.button(1, Control::Front, true);
    r.accelerate(1, Direction::Up, 1);
    r.pump(1);
    assert_eq!(
        r.outputs(),
        [wheel(Direction::Down, 8), wheel(Direction::Down, 8)]
    );
    assert_eq!(r.engine.next_due(), Some(16));
    for _ in 0..4 {
        r.pump(16);
    }
    assert_eq!(
        r.outputs()[2..],
        [
            wheel(Direction::Up, 8),
            wheel(Direction::Up, 8),
            wheel(Direction::Up, 8),
            wheel(Direction::Up, 8)
        ]
    );
    assert_eq!(r.engine.next_due(), Some(31));
}
#[test]
fn scroll_interrupts_game_then_resumes_pending_cycle_after_source_release() {
    let mut r = Rig::game();
    r.button(0, Control::Middle, true);
    r.select(Some("editor.exe"));
    r.button(10, Control::Rear, true);
    r.button(20, Control::Middle, false);
    r.pump(70);
    assert_eq!(
        r.outputs(),
        [Output::KeyDown(Key::R), wheel(Direction::Down, 0)]
    );
    r.button(71, Control::Rear, false);
    assert_eq!(r.engine.next_due(), Some(60));
    r.pump(71);
    r.pump(91);
    r.pump(111);
    assert_eq!(
        r.outputs(),
        [
            Output::KeyDown(Key::R),
            wheel(Direction::Down, 0),
            Output::KeyUp(Key::R),
            Output::KeyDown(Key::LeftCtrl),
            Output::KeyUp(Key::LeftCtrl)
        ]
    );
    assert_eq!(r.engine.active_count(), 0);
}
#[test]
fn interrupted_axe_resumes_pending_cancel_even_with_both_sources_released() {
    let mut r = Rig::game();
    r.button(0, Control::Front, true);
    r.button(0, Control::Middle, true);
    r.button(10, Control::Primary, true);
    r.button(20, Control::Middle, false);
    r.button(20, Control::Front, false);
    r.pump(200);
    assert_eq!(r.engine.next_due(), Some(150));
    r.pump(200);
    assert_eq!(
        r.outputs(),
        [
            Output::KeyTap(Key::B),
            Output::Click(MouseButton::Primary),
            Output::KeyTap(Key::LeftCtrl)
        ]
    );
    assert_eq!(r.engine.next_due(), Some(400));
    r.pump(400);
    assert_eq!(r.engine.active_count(), 0);
}
#[test]
fn paused_wait_resumes_at_original_future_deadline_not_restarted_delay() {
    let mut r = Rig::game();
    r.button(0, Control::Front, true);
    r.button(0, Control::Middle, true); // axe cancel due 150
    r.button(10, Control::Primary, true);
    r.button(11, Control::Primary, false);
    r.pump(40);
    assert_eq!(r.engine.next_due(), Some(150));
    r.pump(149);
    assert_eq!(r.outputs().len(), 2);
    r.pump(150);
    assert_eq!(r.outputs().last(), Some(&Output::KeyTap(Key::LeftCtrl)));
}
#[test]
fn failed_new_action_leaves_paused_predecessor_schedule_unchanged() {
    let mut r = Rig::game();
    r.button(0, Control::Rear, true);
    r.button(10, Control::Front, true);
    r.fail_next();
    r.button(10, Control::Primary, true);
    assert_eq!(r.engine.active_count(), 1);
    assert_eq!(r.engine.next_due(), Some(30));
    r.pump(30);
    assert_eq!(
        r.outputs(),
        [Output::KeyTap(Key::Space), Output::KeyTap(Key::Space)]
    );
}

#[test]
fn short_game_taps_start_and_complete_begun_actions() {
    for (control, front, expected) in [
        (Control::Rear, false, Output::KeyTap(Key::Space)),
        (Control::Rear, true, Output::KeyTap(Key::E)),
        (Control::Primary, true, Output::Click(MouseButton::Primary)),
        (
            Control::Secondary,
            true,
            Output::Click(MouseButton::Secondary),
        ),
        (Control::Middle, false, Output::KeyDown(Key::R)),
        (Control::Middle, true, Output::KeyTap(Key::B)),
    ] {
        let mut r = Rig::game();
        if front {
            r.button(0, Control::Front, true);
        }
        r.button(0, control, true);
        r.button(0, control, false);
        assert_eq!(r.outputs(), [expected]);
        if control == Control::Middle {
            if front {
                r.pump(150);
                r.pump(350);
                assert_eq!(r.outputs().last(), Some(&Output::KeyTap(Key::LeftCtrl)));
            } else {
                for now in [60, 80, 100] {
                    r.pump(now);
                }
                assert_eq!(r.outputs().last(), Some(&Output::KeyUp(Key::LeftCtrl)));
            }
        } else {
            r.pump(30);
        }
        assert_eq!(r.engine.active_count(), 0);
    }
}

#[test]
fn every_game_action_deduplicates_on_top_and_below_an_interruption() {
    for (control, front, interrupter) in [
        (Control::Rear, false, Control::Middle),
        (Control::Rear, true, Control::Primary),
        (Control::Primary, true, Control::Secondary),
        (Control::Secondary, true, Control::Primary),
        (Control::Middle, false, Control::Rear),
        (Control::Middle, true, Control::Primary),
    ] {
        let mut r = Rig::game();
        if front {
            r.button(0, Control::Front, true);
        }
        r.button(0, control, true);
        for _ in 0..4 {
            r.button(1, control, true);
        }
        assert_eq!(r.outputs().len(), 1);
        assert_eq!(r.engine.active_count(), 1);
        r.button(2, interrupter, true);
        for _ in 0..4 {
            r.button(3, control, true);
        }
        assert_eq!(r.outputs().len(), 2);
        assert_eq!(r.engine.active_count(), 2);
    }
}

#[test]
fn deferred_failures_are_generation_owned_even_below_newer_actions() {
    let mut r = Rig::game();
    r.button(0, Control::Middle, true);
    let deposit = r.engine.emission_owner();
    assert!(deposit.is_some());
    r.button(10, Control::Rear, true);
    let space = r.engine.emission_owner();
    assert_ne!(space, deposit);
    r.engine.input_failed(20, deposit);
    assert_eq!(r.engine.active_count(), 1);
    assert_eq!(r.engine.next_due(), Some(40));
    r.pump(40);
    assert_eq!(r.outputs().last(), Some(&Output::KeyTap(Key::Space)));
    r.engine.input_failed(41, deposit); // stale generation cannot stop Space
    assert_eq!(r.engine.active_count(), 1);
    r.engine.input_failed(42, space);
    assert_eq!(r.engine.active_count(), 0);
    assert!(!r.outputs().contains(&Output::KeyUp(Key::R)));
    r.button(43, Control::Rear, true);
    assert_ne!(r.engine.emission_owner(), space);
    r.engine.input_failed(44, space); // an old failure cannot kill the restart
    assert_eq!(r.engine.active_count(), 1);
}

#[test]
fn idle_emission_failure_has_no_repeating_owner() {
    let mut r = Rig::game();
    r.button(0, Control::Rear, true);
    let space = r.engine.emission_owner();
    r.select(Some("editor.exe"));
    assert!(r.wheel(10, Direction::Up));
    assert_eq!(r.engine.emission_owner(), None);
    r.engine.input_failed(11, None);
    assert_eq!(r.engine.active_count(), 1);
    r.button(12, Control::TiltLeft, true);
    assert_eq!(r.engine.emission_owner(), None);
    r.engine.input_failed(13, None);
    r.pump(30);
    assert_eq!(r.engine.emission_owner(), space);
    assert_eq!(r.outputs().last(), Some(&Output::KeyTap(Key::Space)));
}

#[test]
fn deferred_success_rebases_emission_relative_waits_including_paused_phases() {
    let mut r = Rig::game();
    r.button(0, Control::Middle, true);
    let deposit = r.engine.emission_owner();
    r.engine.input_emitted(25, deposit);
    assert_eq!(r.engine.next_due(), Some(85));
    r.button(30, Control::Rear, true);
    let space = r.engine.emission_owner();
    r.engine.input_emitted(35, space);
    assert_eq!(r.engine.next_due(), Some(65));
    r.button(40, Control::Rear, false);
    r.pump(65);
    assert_eq!(r.engine.next_due(), Some(85));
    r.pump(85);
    r.engine.input_emitted(90, deposit); // successful R up
    r.engine.input_emitted(95, deposit); // successful Ctrl down, latest output
    assert_eq!(r.engine.next_due(), Some(115));
    r.pump(114);
    assert_eq!(r.outputs().last(), Some(&Output::KeyDown(Key::LeftCtrl)));
    r.pump(115);
    assert_eq!(r.outputs().last(), Some(&Output::KeyUp(Key::LeftCtrl)));
    r.engine.input_emitted(120, deposit);
    assert_eq!(r.engine.next_due(), Some(140));
}

#[test]
fn deferred_scroll_failure_records_failure_time_for_retention() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.accelerate(0, Direction::Down, 2);
    r.pump(1);
    let scroll = r.engine.emission_owner();
    assert!(scroll.is_some());
    r.engine.input_failed(100, scroll);
    assert_eq!(r.engine.active_count(), 0);
    r.button(101, Control::Rear, false);
    r.button(3099, Control::Front, true);
    assert_eq!(r.level(), BigUint::from(2u32));
    r.button(3100, Control::Front, false);
    r.button(6100, Control::Rear, true);
    assert_eq!(r.level(), BigUint::from(0u32));
}

#[test]
fn deferred_chunk_ack_delays_only_after_last_chunk() {
    let mut r = Rig::desktop();
    r.button(0, Control::Rear, true);
    r.accelerate(0, Direction::Down, 11);
    r.pump(1);
    let scroll = r.engine.emission_owner();
    r.engine.input_emitted(10, scroll);
    assert_eq!(r.engine.next_due(), Some(10));
    r.pump(10);
    r.engine.input_emitted(20, scroll);
    assert_eq!(r.engine.next_due(), Some(35));
}

#[test]
fn delivery_acknowledgement_rebases_a_phase_already_paused_by_newer_input() {
    let mut r = Rig::game();
    r.button(0, Control::Middle, true);
    let deposit = r.engine.emission_owner();
    r.button(10, Control::Rear, true);
    r.engine.input_emitted(20, deposit);
    r.button(21, Control::Rear, false);
    r.pump(40);
    assert_eq!(r.engine.next_due(), Some(80));
    r.pump(79);
    assert_eq!(r.outputs().len(), 2);
    r.pump(80);
    assert_eq!(r.outputs().last(), Some(&Output::KeyDown(Key::LeftCtrl)));
}
