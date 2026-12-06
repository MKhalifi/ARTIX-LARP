# ARTIX

A modified version of [ARTIX](https://github.com/Marvisak/ARTIX), a
compatibility layer that runs an Xbox Series title natively on Windows from
files the user supplies.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's
developer or publisher.

## What this fork adds

- **Ultimate unlock**: the owned add-ons' licences (Ultimate, Vice City) read valid; toggle with `ultimate_unlock` / `ARTIX_ULTIMATE_UNLOCK`.

## Credits

- **[ARTIX](https://github.com/Marvisak/ARTIX)** by Marvisak and its
  contributors is the base of everything here. Licensed GPL-3.0-or-later; so
  is this fork.
- **[XCL](https://github.com/ivall/xcl)** by ivall and its contributors
  (GPL-2.0-only) was used as a reference for how the same title behaves under
  another layer. Fixes inspired by it were written anew in ARTIX's code.
- **[Darner](https://git.gtahub.st/TrustNo1/Darner)** by TrustNo1 and its
  contributors (GPL-3.0) is the source of the mouse and keyboard support:
  the bindings, the 1:1 look hook and the map and menu hooks were ported
  from its v2026.12.04.01 release.

## Building

Requirements: Windows 10/11 x64, Rust (pinned in `rust-toolchain.toml`), a
C++17 compiler, and `dxc` (the one `DXC` names, else the newest of the Windows
Kits, else `dxc` on the path).

```powershell
cargo build --release -p artix
target\x86_64-pc-windows-gnu\release\artix.exe run <game dir>\<the title's exe> --execute
```

The prebuilt Windows executable is available at [dist/ARTIX.exe](dist/ARTIX.exe).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
