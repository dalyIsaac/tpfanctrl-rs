# tpfanctrl

Fan control for ThinkPads on Windows 10 and 11 (x64). A Rust port of
[TPFanCtrl2](https://github.com/Shuzhengz/TPFanCtrl2) that works with Secure Boot and memory
integrity turned on. Instead of TVicPort it uses [PawnIO](https://pawnio.eu), a signed open-source
driver.

![Main window](https://raw.githubusercontent.com/dalyIsaac/tpfanctrl-rs/main/docs/screenshot.png)

- **Modes**: BIOS (the firmware decides), smart (one or two temperature curves), manual.
- **Tray icon** showing the highest temperature, coloured by how hot it is. Hover for a summary,
  click to show or hide the window, right-click for all sensors, modes and fan levels.
- **Dual-fan models** are supported.
- **Compatible with your `TPFanControl.ini`.**
- **Fails safe**: the fan goes back to the firmware on exit, when the lid closes, on suspend, after
  repeated read errors, and, thanks to a small second process, if the program crashes.

> [!WARNING]
> Controlling the fan yourself can overheat your laptop. Use this at your own risk.

> [!IMPORTANT]
> It starts in BIOS mode, which leaves the fan to the firmware. Check that temperatures and fan speed
> are plausible before you choose another mode.

To look around without a ThinkPad or the driver, run `tpfanctrl.exe --demo`.

## Installing

Extract the release to any folder and run this in it:

```powershell
powershell -ExecutionPolicy Bypass -File .\setup.ps1 -Startup
```

It asks for administrator rights, installs PawnIO with winget if it is missing, copies the program to
`C:\Program Files\tpfanctrl` and starts it. The release is not signed, so Windows may warn that the
publisher is unknown. Leave out `-Startup` if it should not start at logon. It applies to the account
that gives the administrator rights, so it does not help if that is not the one you log on with.

If you have used TPFanCtrl2, first exit and remove it as in step 3 below, and put your
`TPFanControl.ini` next to `setup.ps1`, which copies it if none is installed yet. It takes effect at
once, so consider setting `Active=1` in it for the first start.

To update, do the same with the new release; your installed `TPFanControl.ini` and startup task are
kept. To remove the program and its settings, use `-Uninstall` instead.

### By hand

1. Install PawnIO from [pawnio.eu](https://pawnio.eu), or with

   ```powershell
   winget install namazso.PawnIO
   ```

2. Extract the release to a folder that only administrators can write to, such as
   `C:\Program Files\tpfanctrl`. Keep the two `.bin` files next to `tpfanctrl.exe`.
3. If you have used TPFanCtrl2, exit it and remove its startup shortcut; only one of the two can run.
   If it runs as a service, remove that in a terminal opened as administrator, in its folder:

   ```powershell
   net stop TPFanControl
   .\fancontrol.exe -u
   ```

   Copy your `TPFanControl.ini` to the folder with the new `tpfanctrl.exe`. It takes effect at once,
   so consider setting `Active=1` in it for the first start.
4. Start `tpfanctrl.exe`. It asks for administrator rights, which PawnIO requires. The release is not
   signed, so Windows may warn that the publisher is unknown. If there is no `TPFanControl.ini`, it
   creates one.
5. Once everything works, set `Active=2` to start in smart mode. To start at logon, run this in the
   folder, in a terminal opened as administrator:

   ```powershell
   .\tpfanctrl.exe --install-startup --minimized
   ```

   Options given with it, such as `--minimized`, also apply at logon. Repeat it after moving the
   folder.

To update, exit the program and replace all files; the release does not contain a
`TPFanControl.ini`. To uninstall, exit it, run `.\tpfanctrl.exe --uninstall-startup` and delete the
folder. PawnIO is removed separately, in the Windows settings; other programs may use it, too.

Fan and temperature sensors are connected to the embedded controller (EC), which only kernel code
can access. PawnIO does that by running small signed modules, the `.bin` files, which only give
access to the ports of the EC.

## Using it

`TPFanControl.ini`, next to the program, holds the settings and explains each of them. Use *Edit
configuration*, then *Reload*. `Active` only sets the mode for the next start. Changes to the window
and process priority need a restart.

*Edit*, next to the curve in the window, changes the fan curve of the profile shown. Drag the steps,
or select one with Tab or Page Up and Page Down and move it with the arrow keys. Double-click the
chart, or use *Add step*, to add one; Delete removes the selected one. *Later when heating* and
*Later when cooling* are `hystUp` and `hystDown`: they delay entering the step from the cooler and
from the hotter side. Below them is where the step really starts. The window warns of curves that
may let the laptop get too hot, but only you can decide. *Save* takes effect at once if the profile
is in use, and only changes the `Level` lines of that profile in `TPFanControl.ini`; until then, the
fan follows the old curve. Like *Reload*, it also applies other changes made to the file in the
meantime. *Cancel* or Escape discards the changes, after asking once. Temperatures are kept in whole
°C, so values in °F can differ from the file by one.

To edit the other profile, select it first. This also starts smart mode, but you can go back to
*BIOS* and edit the curve there.

Closing the window only hides it: the fan stays under control, and unsaved changes to a curve wait
in the window. *Exit* ends the program and hands the fan back to the firmware.

| Option | |
| --- | --- |
| `--demo` | Simulated laptop |
| `--minimized` | Start in the notification area |
| `--config <file>` | Use another configuration file |
| `--install-startup`, `--uninstall-startup` | Start at logon, through a scheduled task |
| `--force` | Run on machines not recognised as ThinkPads |

### If it does not work

- The window shows what is wrong. *Try again* helps after installing PawnIO.
- `Log2File=1` writes the log to `TPFanControl.log`, next to the program.
- If your ThinkPad is not recognised as one, use `--force`.
- If TPFanControl is said to be running although you cannot see it, it may run as a service. Remove
  that as described above. If it has been removed without stopping it, restart Windows.

### Differences from TPFanCtrl2

- Starting as a Windows service (`-i`, `-u`, `-s`) is replaced by `--install-startup`: services
  cannot show a tray icon.
- `SensorOffset` is subtracted once. TPFanCtrl2 subtracts it twice for the highest temperature.
- Each profile uses its own hysteresis values. TPFanCtrl2 keeps those of the first.
- Fan levels in curves must be 0-7, 64 or 128; others are skipped with a warning in the log.
- If no sensor delivers a temperature, that counts as a read error and not as 0 °C.
- After too many read errors, or about a minute of them, the program stays open in BIOS mode instead
  of exiting.
- A level that waits for its `hystUp` does not keep the fan from the levels below it. TPFanCtrl2 can
  leave the fan off in that case. Of several levels for the same temperature, the last one counts.
- Not included: Bluetooth switch, slim window (`SlimDialog`), and the named pipe for the separate
  `TPFCIcon` program.

## Development

| Path | |
| --- | --- |
| `crates/ec` | EC protocol |
| `crates/core` | Configuration, fan logic, tray content, simulator. No OS or UI code |
| `crates/app` | The program: [GPUI](https://gpui.rs) window, tray icon, PawnIO client, watchdog |
| `pawnio` | The signed PawnIO modules |

```sh
cargo test --workspace
cargo kani -p tpfan-core && cargo kani -p tpfan-ec  # optional, needs Kani
cargo run -p tpfanctrl -- --demo
```

To run your own build with real hardware, copy the files from `pawnio` next to `tpfanctrl.exe`. The
app builds on Windows with the Visual Studio C++ tools. It also runs on Linux, in demo mode only,
for work on the UI.

CI builds and tests everything on Windows, tries the PawnIO client with the real driver, and
operates the real window and tray icon in demo mode. Each push to `main` that passes
creates a release, such as `v0.1.57`: the version in `Cargo.toml` and the number of the CI run. It
does not if only Markdown files have changed since the last release. A pushed tag like `v1.0.0`
always creates one.

Beyond ordinary tests, there are two kinds of checks for the parts that matter for safety:

- Proofs with [Kani](https://model-checking.github.io/kani/), which cover all inputs within the
  stated bounds. For the EC protocol: only the two fan registers are ever written, the firmware's
  bits in the one that selects a fan are kept, and a fan at a level of ours is never taken for one
  the firmware controls, even if port accesses fail or writes get lost. For curves of up to four
  levels from 0 to 7: the fan is never slower than a rising curve demands, and does not go back and
  forth at a constant temperature.
- Properties tested with [proptest](https://proptest-rs.github.io/proptest/): random sequences of
  temperatures, commands, EC faults and watchdog crashes against a simulated EC with two fans. The
  fan must never be left without someone to hand it back, and must recover once the faults end.

Both rely on a model of the EC. They do not show that a real one behaves like it.

### Safety

- Of all EC registers, the program only ever writes the two for the fan.
- Before it first changes the fan, it starts a second `tpfanctrl.exe`, the watchdog. If the program
  ends without having handed the fan back to the firmware, or hangs for three minutes, the watchdog
  does that. It cannot help if both are killed, for example by ending the whole process tree.

## License

[MIT](LICENSE). The PawnIO modules in `pawnio` are [LGPL-2.1-or-later](https://github.com/dalyIsaac/tpfanctrl-rs/blob/main/pawnio/COPYING).
TPFanCtrl2, on whose behaviour this is based, is in the public domain. The way PawnIO is used follows
[mews-se/TPFanCtrl2](https://github.com/mews-se/TPFanCtrl2), also in the public domain.
