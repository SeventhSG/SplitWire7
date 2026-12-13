<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/lockup-on-dark.png">
    <img alt="SplitWire7" src="docs/brand/lockup-on-light.png" width="360">
  </picture>
</p>

**Send each Windows app through the network connection you choose.**

Torrents over your phone's USB tether, your browser over home Ethernet, a game launcher over Wi-Fi. All at the same time, each app on its own connection, without touching the Windows routing table.

SplitWire7 is a small native Windows app written in Rust. No web view, no local server, no background service, no telemetry.

![SplitWire7 main window](docs/screenshot.png)

![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0b1f17?style=flat-square)
![Language](https://img.shields.io/badge/made%20with-Rust-3ecf9a?style=flat-square)
![License](https://img.shields.io/badge/license-MIT-a1a1aa?style=flat-square)

---

## Contents

- [Why](#why)
- [Features](#features)
- [Requirements](#requirements)
- [Install](#install)
- [Using it](#using-it)
- [Command line](#command-line)
- [How it works](#how-it-works)
- [Limitations](#limitations)
- [Safety and privacy](#safety-and-privacy)
- [Troubleshooting](#troubleshooting)
- [Building from source](#building-from-source)
- [Project layout](#project-layout)
- [License](#license)

## Why

Windows sends all internet traffic through one "best" connection. If you plug in a phone for USB tethering, that usually becomes the default and everything moves onto it, or nothing does.

Sometimes you want a split instead:

- a torrent client on mobile data so it does not slow down the home network
- the browser and games on the fast, low latency home line
- one app on a second connection for testing, or because a network blocks it

SplitWire7 lets you pick the connection per app, in one window.

## Features

- **Per-app connection.** Pick any adapter for any program: Ethernet, Wi-Fi, a phone shared over USB, cellular modems.
- **Catches the whole app.** Child processes are routed from their first instruction, so a browser's separate network process follows the browser. While SplitWire7 runs, every process started from the app's folder is caught too: helpers, updaters, a copy started from the Start menu.
- **Blocks instead of leaking.** With "Block if the adapter drops" on (the default), an app whose connection disappears loses network access. It does not quietly move onto another connection.
- **Local network keeps working.** Traffic to your router, printers, casting devices and other private addresses keeps its usual route.
- **Pick apps from a list.** **Add app** lists the apps using the network right now and your installed apps, with icons. An app's updater, helpers and background services are added with it as one entry.
- **Live traffic.** Each connection shows its link speed, live download and upload speed, and data used since SplitWire7 started. Run SplitWire7 as administrator to see the same numbers for each app.
- **On/off switch.** Turn routing off from the window or the tray. Routed apps switch to the Windows default within a second, without restarting, and go back to their connection when you turn it on.
- **Lives in the tray.** Closing or minimizing the window keeps SplitWire7 running in the notification area, so apps stay routed. Optionally start it with Windows. Quit from the tray icon.
- **Desktop shortcuts.** One click makes a shortcut that starts the app already routed, without opening SplitWire7.
- **Follows the adapter.** If a phone tether reconnects with a new address, routed apps pick it up within two seconds. If Windows gives the phone a new adapter id (another USB port), SplitWire7 recognises the same device.
- **32-bit and 64-bit apps.** uTorrent classic is 32-bit, browsers are 64-bit. Both work.
- **Small and native.** A single 11 MB executable plus four small helper files.

## Requirements

- Windows 10 or Windows 11, 64-bit (x64)
- An adapter with its own internet access: a second network card, Wi-Fi, a USB tethered phone or similar

No drivers are installed and no system settings are changed.

## Install

Download from [Releases](https://github.com/SeventhSG/SplitWire7/releases/latest):

- **`SplitWire7-<version>-setup-x64.exe`** (recommended). Installs for your user only, no administrator prompt, into `%LOCALAPPDATA%\Programs\SplitWire7`. Adds a Start menu entry, and optionally a desktop shortcut and Start with Windows. Uninstall from Windows Settings > Apps.
- **`SplitWire7-<version>-portable-x64.zip`**. Unzip into a folder **you can write to** (for example `C:\Tools\SplitWire7`) and run `SplitWire7.exe`. Keep all files together:

  | File | Purpose |
  |---|---|
  | `SplitWire7.exe` | The app |
  | `sw7hook64.dll`, `sw7hook32.dll` | Loaded into routed apps (64 and 32-bit) |
  | `sw7-inject64.exe`, `sw7-inject32.exe` | Small helpers for apps of the other bitness |

Avoid `C:\Program Files` for the portable copy: SplitWire7 writes short-lived files next to itself when it routes an app that is already running.

The files are not code-signed yet, so Windows SmartScreen may say "Windows protected your PC". Choose **More info > Run anyway**, or check the download against `SHA256SUMS.txt` first:

```powershell
Get-FileHash .\SplitWire7-0.1.0-setup-x64.exe -Algorithm SHA256
```

Your settings (`%APPDATA%\SplitWire7`) are kept when you update or uninstall.

## Using it

1. **Add app** and pick the program from the list (apps using the network now come first), or use **Browse...** for any `.exe`.
2. Click the connection under the app's name and pick the adapter it should use. A tethered phone is picked by default when one is connected.
3. **Launch** it from SplitWire7, or use **⋯ > Add desktop shortcut** and start it from the desktop from then on.

The **Connections** row shows every adapter, its address, which one Windows currently uses by default, and how many of your apps use each one. An adapter without a default gateway is marked "no internet".

A green **Running** next to an app means at least one of its processes is alive. A warning icon on the connection means the chosen adapter is not connected right now; Launch is disabled until it is back.

**Block if the adapter drops** applies to all apps:

- **On** (recommended): if the chosen connection disappears, the app's new connections fail. Nothing leaks onto your other connections.
- **Off**: the app falls back to whatever Windows would normally use.

Changing an app's connection while it runs takes effect the next time it starts.

The **On** switch at the top turns all routing off and on. While it is off, the tray icon turns grey.

Closing the window hides SplitWire7 in the tray. Right-click the tray icon for **Open**, **Routing on**, **Start with Windows** and **Quit SplitWire7**.

## Command line

`SplitWire7.exe` also works from a terminal:

```text
SplitWire7 --list                              List adapters with id, type, state and address
SplitWire7 --run <adapter> <exe> [args...]     Start any program routed, wait, return its exit code
SplitWire7 --attach <adapter> <pid>            Route a process that is already running
SplitWire7 --catalog                           List the apps the Add panel offers
SplitWire7 --tray                              Start hidden in the tray (used by Start with Windows)
SplitWire7 --launch <rule id>                  What desktop shortcuts call
```

`<adapter>` is the name shown in Windows (`"Wi-Fi"`) or its id from `--list`.

A quick way to see it work, comparing your public address on two connections:

```powershell
.\SplitWire7.exe --run "Ethernet"   curl.exe -s -o home.txt   https://api.ipify.org
.\SplitWire7.exe --run "Wi-Fi" curl.exe -s -o wifi.txt https://api.ipify.org
Get-Content home.txt, tether.txt
```

## How it works

Windows uses the *strong host* model for sending: a packet whose source address belongs to one adapter leaves through that adapter, using that adapter's own gateway. SplitWire7 makes sure an app's sockets get the chosen adapter's address before they connect.

1. **Launch.** The app is created suspended, `sw7hook` is loaded into it, then it is resumed. The hook is in place before the app runs a single instruction.
2. **Hook.** Inside the app, `sw7hook` intercepts `bind`, `connect`, `WSAConnect`, `sendto` and `WSASendTo` (using [MinHook](https://github.com/TsudaKageyu/minhook)):
   - a socket about to reach an internet address is first bound to the chosen adapter's IPv4 or IPv6 address
   - a socket the app binds to "any address" (servers, listening ports, torrent clients) is bound to the adapter instead
   - loopback and private network destinations are left alone
   - if the adapter has no address of the needed family, the connection fails (in strict mode), and apps fall back to the other family as they normally do
3. **Children.** `CreateProcessInternalW` is hooked too. Every child process is started suspended, gets the hook, and inherits the settings, even when the parent passes its own environment block. A 64-bit app starting a 32-bit child (or the reverse) uses the matching `sw7-inject` helper.
4. **Watcher.** Once a second, SplitWire7 looks for processes whose executable lives in a listed app's folder and attaches to the ones it has not seen yet. This is what catches processes the app did not start itself. Folders shared with unrelated programs (`C:\Windows`, the root of `Program Files`, a drive root) only match the exact `.exe`.
5. **Addresses.** The hook asks Windows for the adapter's current addresses every two seconds, so DHCP changes on a tether are followed.

Nothing is changed system wide: no routes, no metrics, no firewall rules, no drivers. Close the app and everything is as it was.

## Limitations

Read these before relying on it.

- **DNS lookups use the Windows default connection.** Name resolution is done by the Windows DNS Client service, not by the app, so the *lookup* (not the traffic) can go over another connection. Browsers with built-in DNS (secure DNS / DNS over HTTPS) send those queries through the routed connection.
- **Connections opened before an app was caught keep their path** until they reconnect. This only applies to processes caught by the watcher; apps started from SplitWire7 or its shortcuts are routed from the start. The watcher checks once a second, so a process started elsewhere can make connections in its first second before it is caught.
- **The watcher runs only while SplitWire7 is running** (window or tray). Launch and shortcuts work without it.
- **Processes running as administrator or as a service** can only be caught when SplitWire7 also runs as administrator. The app's row tells you when this happens.
- **Do not use it with games that have anti-cheat.** SplitWire7 loads a DLL into the routed process, which anti-cheat systems can treat as tampering. The same goes for software with strict anti-tamper protection.
- **Antivirus may warn** about the DLL loading technique, since malware uses it too. The source is here for you to read and build yourself.
- **Sandboxed processes** (browser renderer tabs) usually refuse the hook. They do not open network connections themselves, so this does not leak traffic.
- **Raw sockets, kernel drivers and other apps' VPN tunnels** are not covered. `WSASendMsg` (rare outside QUIC stacks that do not connect their sockets first) is not hooked yet.
- **x64 Windows only.** Windows on ARM is not supported.

## Safety and privacy

- SplitWire7 makes **no network requests of its own**. There is no telemetry, no update check, no account.
- Settings live in `%APPDATA%\SplitWire7\config.json`: the program paths you added and the adapter each one uses. Nothing else.
- The injector helpers only load a file named `sw7hook32.dll` or `sw7hook64.dll`; they refuse anything else.
- It only touches processes you choose, with your own user rights.
- **Running as administrator** (for per-app numbers or to route elevated apps) loads `sw7hook64.dll` from the install folder into elevated processes. That folder is writable by your user account, so any program already running as you could swap the file and gain administrator rights the next time SplitWire7 routes an elevated app. Only run SplitWire7 as administrator on a machine you trust, and close it again when you are done.

## Troubleshooting

**The app still uses the wrong connection.**
Connections an app opened before it was routed keep their path. Close every copy of the app (check the system tray), then launch it from SplitWire7 so it is routed from its first instruction.

**I switched an app to another adapter and nothing changed.**
A running app keeps the adapter it was started with. Restart the app after changing its connection.

**The tether shows "no internet".**
That adapter has no default gateway, so Windows has no internet route over it. Check that tethering is enabled on the phone and that the phone has data.

**An app's row says part of it runs as administrator.**
Right click `SplitWire7.exe` > *Run as administrator*.

**See what the hook is doing.**
The hook writes short messages to the Windows debug output, prefixed `[sw7]`. Watch them with [DebugView](https://learn.microsoft.com/sysinternals/downloads/debugview).

## Building from source

You need [Rust](https://rustup.rs) (stable, MSVC toolchain) and the Visual Studio C++ build tools, which the Rust installer offers.

```powershell
rustup target add i686-pc-windows-msvc
git clone https://github.com/SeventhSG/SplitWire7.git
cd SplitWire7
.\build.ps1
```

`build.ps1` builds the 64-bit app and hook, the 32-bit hook and helper, and puts all five files in `dist\`.

`.\build.ps1 -Release` also builds the installer (needs [Inno Setup 7](https://jrsoftware.org/isinfo.php)), the portable zip and `SHA256SUMS.txt` in `release\`.

Run the tests with `cargo test`.

## Project layout

```text
app/      SplitWire7.exe: window (Slint), rules, launcher, process watcher, shortcuts
  ui/     app.slint, the whole interface
hook/     sw7hook DLL: socket and CreateProcess hooks loaded into routed apps
inject/   sw7-inject helper for apps of the other bitness
common/   adapter discovery, DLL injection, environment block handling
build.ps1 builds everything into dist\
```

## License

SplitWire7 is released under the [MIT License](LICENSE). Copyright (c) 2026 [SeventhSG](https://github.com/SeventhSG).

The interface is built with [Slint](https://slint.dev), used under the Slint Royalty-free Desktop, Mobile, and Web Applications License 2.0. The wordmark is drawn from [Geist](https://github.com/vercel/geist-font) (SIL Open Font License 1.1). Hooks use [MinHook](https://github.com/TsudaKageyu/minhook) (BSD 2-Clause) through the [minhook](https://crates.io/crates/minhook) crate (MIT).

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)
