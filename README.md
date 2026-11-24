# Mouse profiles

A personal Windows x64 mouse remapper written in Rust, shared as a starting point
for source-level customization. It includes desktop scrolling and a Deep Rock
Galactic profile. Bindings and timings live in the source, not a configuration file.

The remapper uses Windows input hooks and `SendInput`; no AutoHotkey runtime,
vendor application or administrator privileges are required. Your mouse must
already emit the expected keys, or you can use those keys from a keyboard.

## Build

Install:

- [Rust](https://rustup.rs/) with the stable `x86_64-pc-windows-msvc` toolchain.
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
  with **Desktop development with C++**, including the MSVC x64/x86 build tools
  and a Windows SDK.

From PowerShell in this repository:

```powershell
cargo build --release --locked
.\target\release\mouse-profiles.exe --help
.\target\release\mouse-profiles.exe --run
```

Exit through the tray menu or close the console. A second `--run` replaces the
prior instance in the same Windows session and resets its scrolling speed memory.
Do not run another remapper alongside it. See [running and diagnostics](DEPLOYMENT.md)
for optional startup setup and test modes.

## Included profiles

The rear/front side controls are **F13/F14**; left/right tilt are **F15/F16**.
Ordinary mouse Back/Forward buttons are not aliases for these keys. This program
does not change mouse firmware, vendor assignments or DPI settings.

The game profile is selected when the foreground process name exactly matches
`FSD-Win64-Shipping.exe` (case-sensitive), checked approximately every 500 ms.
All other applications use the desktop profile.

| Input | Desktop | Deep Rock Galactic |
| --- | --- | --- |
| F13 held | Scroll down | Repeat Space |
| F14 held | Scroll up | Chord modifier |
| F15 / F16 | Back / Forward clicks | Pass through |
| Wheel | One notch per event; adjust speed during a side hold | Pass through |
| F14 then F13 | Select down direction | Repeat E |
| F14 then primary / secondary | Ordinary clicks | Rapid clicks |
| Middle held | Ordinary | Repeat R/Ctrl deposit sequence |
| F14 then middle | Ordinary | Repeat B/Ctrl axe sequence |

Standalone mappings require no Ctrl, Shift, Alt or Windows modifier. Game chords
accept held modifiers; rapid taps/clicks preserve them.

During side scrolling, three net wheel events in the scrolling direction increase
speed; three opposing events decrease it. The initial gaps are 60, 30 and 15 ms
per notch, followed by two, four and successively doubled notches every 15 ms.
The latest side press selects direction. Speed and partial adjustment are retained
for idle intervals shorter than 3000 ms. There is no configured speed cap;
extreme acceleration can produce app-visible wheel deltas that differ from the
requested counts.

Desktop side scrolling stops on release or foreground-window change. Started
game actions can continue across application changes: release their participating
controls before switching windows. New actions pause earlier ones, which resume
their pending phase. Deposit and axe finish a started cycle after source release.
An input failure abandons the action without compensating R/Ctrl releases;
physically tap and release an affected key if its logical state is stuck.

## Customize

Edit the source and rebuild with `cargo build --release --locked`:

| Change | Entry point |
| --- | --- |
| App matching | `GAME` and `Engine::evaluate_profile` in [`src/engine.rs`](src/engine.rs) |
| Input key assignments | `control` in [`src/native/input.rs`](src/native/input.rs); keep native hold tracking and diagnostics consistent when changing reserved keys |
| Desktop/game bindings and chord precedence | `Engine::handle` in [`src/engine.rs`](src/engine.rs) |
| Output actions and keys | `Rapid::output`, `Engine::start_game` and `Engine::pump` in [`src/engine.rs`](src/engine.rs); `Key` in [`src/lib.rs`](src/lib.rs) and `key_vk` in [`src/native/input.rs`](src/native/input.rs) |
| Scroll, repeat and sequence timings | `Engine::start_scroll`, `Engine::start_game` and `Engine::pump` in [`src/engine.rs`](src/engine.rs); speed retention in `Engine::start_scroll` |
| Profile polling interval | `POLL_INTERVAL` in [`src/native/controller.rs`](src/native/controller.rs) |

Add or adjust scenarios in [`tests/behavior.rs`](tests/behavior.rs) when changing
bindings or timing. These tests drive the production engine through a recording
input/output boundary.

## Headless checks

```powershell
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
.\target\release\mouse-profiles.exe --native-info
```

These commands install no global input hooks and inject no input. They cover the
engine, native adapter helpers and CLI, but do not establish physical mouse feel
or in-game effects. Interactive input-injection diagnostics are separate and
described in [DEPLOYMENT.md](DEPLOYMENT.md).

## License

[MIT](LICENSE).
