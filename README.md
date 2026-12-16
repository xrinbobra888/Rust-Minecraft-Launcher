guys expect bugs and thers pizdec in this launcher pls give me a star and i spend on this update like 300hrs and now 4:50 am on clock and i posting this sheet, i used ai minimum (library used and other stupid sheet guys so don`t fuck me guys(and bully too))
# Void Launcher

A native Minecraft launcher written in Rust (egui UI in `src-tauri/`).

Launch any Minecraft version (Vanilla, Fabric, Quilt, Forge, NeoForge,
LiteLoader, OptiFine) with per-instance game folders, offline accounts,
automatic Java runtime downloads (official Mojang runtimes), several
games running at once, and desktop shortcuts that launch a specific
instance directly (`--instance "<name>"`).

## Run (development)

```powershell
cd src-tauri
cargo tauri dev
```

## Build (release)

```powershell
cd src-tauri
cargo build --release
```

The binary lands in `src-tauri/target/release/void-launcher.exe`.

## First launch

On first start the launcher shows its EULA (see `LICENSE`). Tick the
confirmation box and press Continue — the acceptance is stored as
`eulaAccepted: true` in the launcher config
(`%APPDATA%\minecraft_launcher_rust\launcher_settings.json`).

## License

Custom EULA in [LICENSE](LICENSE) — read it before using, obviously.
The original GPLv3 text is kept in [LICENSE-GPL.txt](LICENSE-GPL.txt).

Void Launcher is an independent project and is not affiliated with,
endorsed by, or sponsored by Mojang Studios or Microsoft.
