# tpfanctrl

Fan control for ThinkPads on Windows 10 and 11 (x64). A Rust port of
[TPFanCtrl2](https://github.com/Shuzhengz/TPFanCtrl2) that needs no TVicPort or any other
third-party driver.

![Main window](docs/screenshot.png)

- **Modes**: BIOS (the firmware decides), smart (one or two temperature curves), manual.
- **Tray icon** showing the highest temperature, coloured by how hot it is. Hover for a summary,
  click to show or hide the window, right-click for all sensors, modes and fan levels.
- **Dual-fan models** are supported.
- **Compatible with your `TPFanControl.ini`.**
- **Fails safe**: the fan goes back to the firmware on exit, when the lid closes, on suspend, after
  repeated read errors, and, because the driver takes care of it, even if the program crashes.

> [!WARNING]
> Controlling the fan yourself can overheat your laptop. Use this at your own risk.

> [!IMPORTANT]
> The kernel driver has not been run on real hardware yet. Automated tests cover its logic, but not
> the driver running in Windows. Start with `Active=0` in `TPFanControl.ini`, which never changes
> the fan, and check that the temperatures are plausible.

To look around without a ThinkPad or the driver, run `tpfanctrl.exe --demo`.

## Installing the driver

Fan and temperature sensors are connected to the embedded controller (EC), which only kernel code
can access. That was TVicPort's job; here it is `tpfan_ec.sys`, a driver of a few kilobytes from
the [`driver`](driver) directory. The program loads it on start and removes it on exit.

**Windows only loads drivers signed through Microsoft**, which requires a paid certificate. This
driver has no such signature, so Windows must be in *test-signing mode* to load it.

What that means:

- Windows then loads *any* self-signed driver that an administrator installs. This weakens your
  protection against malware.
- Secure Boot must be off. Some games with anti-cheat software will not start.
- If you use BitLocker, **have your recovery key at hand** before changing Secure Boot, as Windows
  may ask for it.

If you accept this:

1. Extract the release to a folder that only administrators can write to, such as
   `C:\Program Files\tpfanctrl`.
2. Turn off Secure Boot in the BIOS setup.
3. In PowerShell as administrator, in that folder, sign the driver:

   ```powershell
   powershell -ExecutionPolicy Bypass -File .\sign-driver.ps1
   ```

4. Turn on test-signing mode, then restart:

   ```powershell
   bcdedit /set testsigning on
   ```

5. Start `tpfanctrl.exe`. Exit the original TPFanControl first; only one of them can run.

To undo it, run `bcdedit /set testsigning off`, restart, and turn Secure Boot back on.

If you have a signing certificate accepted by Microsoft, sign `tpfan_ec.sys` with that instead and
skip all of the above.

## Using it

`TPFanControl.ini`, next to the program, holds the settings and explains each of them. Use *Edit
configuration*, then *Reload*. Changes to the window, logging to CSV and process priority need a
restart.

| Option | |
| --- | --- |
| `--demo` | Simulated laptop |
| `--minimized` | Start in the notification area |
| `--config <file>` | Use another configuration file |
| `--install-startup`, `--uninstall-startup` | Start at logon, through a scheduled task |
| `--force` | Run on machines not recognised as ThinkPads |

### Differences from TPFanCtrl2

- Starting as a Windows service (`-i`, `-u`, `-s`) is replaced by `--install-startup`: services
  cannot show a tray icon.
- `SensorOffset` is subtracted once. TPFanCtrl2 subtracts it twice for the highest temperature.
- Each profile uses its own hysteresis values. TPFanCtrl2 keeps those of the first.
- Fan levels in curves must be 0-7, 64 or 128; others are skipped with a warning in the log.
- If no sensor delivers a temperature, that counts as a read error and not as 0 °C.
- After too many read errors the program stays open in BIOS mode instead of exiting.
- Not included: Bluetooth switch, slim window (`SlimDialog`), and the named pipe for the separate
  `TPFCIcon` program.

## Development

| Path | |
| --- | --- |
| `crates/ec` | EC protocol and driver interface. `no_std`, shared by driver and app |
| `crates/core` | Configuration, fan logic, tray content, simulator. No OS or UI code |
| `crates/app` | The program: [GPUI](https://gpui.rs) window, tray icon, driver client |
| `driver` | The kernel driver. Built separately; needs neither WDK nor Visual Studio |

```sh
cargo test --workspace
cargo run -p tpfanctrl -- --demo
cd driver && cargo build --release
```

The driver file is `driver/target/x86_64-pc-windows-msvc/release/tpfan_ec.exe`; rename it to
`tpfan_ec.sys` and put it next to `tpfanctrl.exe`. The app builds on Windows with the Visual Studio
C++ tools. It also runs on Linux, in demo mode only, for work on the UI.

CI builds and tests everything on Windows, compares the driver's structures with Microsoft's
headers, and operates the real window and tray icon in demo mode. Pushing a tag like `v0.1.0`
creates a release.

### How the driver limits access

Drivers that offer unrestricted hardware access are a common way for malware to take over Windows.
This one accepts one administrator process at a time and only allows reading EC registers and
writing the two fan registers. It hands the fan back to the firmware when its handle is closed,
which Windows also does for a crashed process.

## License

[MIT](LICENSE). TPFanCtrl2, on whose behaviour this is based, is in the public domain.
