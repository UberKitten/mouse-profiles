# Running and diagnostics

## Run and stop

Build as described in [README.md](README.md), then start:

```powershell
.\target\release\mouse-profiles.exe --run
```

Use an ordinary, unelevated Windows session. Windows input-injection permission
boundaries apply; a non-elevated remapper cannot inject into an elevated app.
Do not run a competing remapper. Exit through the tray menu or close the console.
Starting a second copy with `--run` replaces the previous same-session instance.

The active remapper starts one hidden copy of itself to observe keyboard raw
releases. This child generates no input and exits with its owner. Observer failure
stops remapping; it is not a service and is not automatically restarted.

Release game action controls before changing applications: started game actions
follow focus. If an input failure leaves R or Ctrl logically held, physically tap
and release that key.

## Optional sign-in startup

1. Stop the remapper before replacing its executable.
2. Copy `target\release\mouse-profiles.exe` to a stable folder you own.
3. Press Win+R, enter `shell:startup`, and create a shortcut to that copy.
4. In shortcut properties, append `--run` after the quoted executable path in
   **Target**, and set **Start in** to its containing folder.

No command in this project changes startup settings automatically. Remove your
shortcut to disable sign-in startup; exit the running remapper separately.
To update, stop it, replace the executable with a new build, then start it again.

## Headless diagnostics

`--help`, `--version` and no arguments do not start remapping.
`--native-info` inspects the process's hook module and desktop without installing
hooks, opening a window or generating input. `cargo test --locked` uses recording
boundaries and helper tests, not desktop injection.

## Interactive diagnostics

These are manual Windows desktop tools, **not** part of `cargo test`:

- `--native-smoke` opens a disposable foreground capture window and injects
  test input into it. It does not replace a normal running instance. Stop normal
  remapping and other remappers yourself before running it. Keep the capture window
  foreground and release controls before starting; containment loss stops the test.
- `--physical-batch` opens a user-operated capture checklist. It begins passive,
  only arming contained outputs after observed F13 interception. Follow the window's
  instructions; Enter, Escape or closing the window ends it. Focus loss pauses it.
- [`tests/native_responsiveness.cpp`](tests/native_responsiveness.cpp) is a separate
  normal-run harness. It requires an already running remapper's exact PID, injects
  F13/wheel events and moves the pointer inside its capture window. Its watchdog can
  stop that remapper, and successful completion leaves it active. Read the source's
  build/run instructions before choosing to use it.

Run interactive diagnostics only in a clear desktop session where you can keep
their capture window foreground. Their results concern controlled Windows input
delivery, not physical-device feel or game behavior.
