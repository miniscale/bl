# WebDAV GUI ignored test runner

`test-webdav-gui.ps1` is the dedicated Windows desktop entry point for the ignored GPUI test:

```text
cargo test --locked hidden_webdav_controls_draw_input_save_test_and_upload -- --ignored --nocapture --test-threads=1
```

The runner starts `cmd.exe`, calls the repository's `msvc-env.cmd` in that same process, and only then invokes the exact Cargo command. It passes the `/d /s /c` command through the raw `ProcessStartInfo.Arguments` string on both supported PowerShell generations; this preserves the nested quotes around an `msvc-env.cmd` path that contains spaces. It does not call `build.cmd`, does not start a Release build, and does not manually change `LOCALAPPDATA`; the test fixture owns its isolated data directory and loopback HTTP server.

## Requirements

- Windows PowerShell 5.1 or PowerShell 7.
- An interactive Windows desktop session. Session 0 and non-interactive processes are rejected before Cargo starts.
- MSVC x64 and the Windows SDK discoverable by `msvc-env.cmd` (or `BILI_VS_DIR` configured for that script).
- Rust Cargo on `PATH`.
- The repository working tree, including `Cargo.lock`.

The test creates a hidden application window, but it still needs the current process to belong to a real interactive desktop session. A service or session 0 is not a valid substitute.

## Normal execution

Run from any directory; the project root defaults to the parent of `scripts`:

```powershell
pwsh -File .\scripts\test-webdav-gui.ps1
```

The default outer timeout is 20 minutes. Override it when a cold dependency build needs longer:

```powershell
pwsh -File .\scripts\test-webdav-gui.ps1 -TimeoutMinutes 30
```

The runner sets `TEMP` and `TMP` to `<project>\target\tmp`, matching `build.cmd`. By default it does **not** set `CARGO_TARGET_DIR`, so Cargo uses its normal target directory and does not force an independent full rebuild. An explicit isolated target is available when desired:

```powershell
pwsh -File .\scripts\test-webdav-gui.ps1 -TargetDir .\target\webdav-gui
```

Use `-LogPath` to choose an evidence log location. Otherwise a timestamped log is written below `target\tmp`:

```powershell
pwsh -File .\scripts\test-webdav-gui.ps1 -LogPath .\target\tmp\webdav-gui.log
```

The log contains the captured Cargo stdout and stderr, with credential-like fixture values redacted. Compiler stderr is retained as normal output and does not fail the run by itself. A successful run requires all of the following:

1. `cmd.exe`/Cargo exits with native code `0`.
2. The output contains the named test line ending in `... ok` exactly once.
3. Parsed Cargo summaries total exactly `1 passed` and `0 failed`.

If Cargo exits nonzero, the runner returns that native exit code. A timeout returns `124` after terminating only the launched `cmd.exe` process tree. If Cargo exits `0` but the exact `1 passed` evidence is absent, the runner returns `1` and refuses to report success.

## Validation without running Cargo

`-DryRun` checks paths and prints the exact command without checking the desktop session. `-ValidateOnly` also checks that the current PowerShell process is interactive and is not in session 0; neither switch starts Cargo:

```powershell
pwsh -File .\scripts\test-webdav-gui.ps1 -DryRun
pwsh -File .\scripts\test-webdav-gui.ps1 -ValidateOnly
```

These modes are for command and parameter validation only. They do not claim that the GUI test, MSVC setup, or Cargo build has run.

## Scope and network boundary

The ignored test itself uses a loopback HTTP fixture and test-local data. The runner does not add an endpoint, account, or network request. It leaves the caller's real `LOCALAPPDATA` unchanged.
