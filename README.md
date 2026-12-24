<img src="src-tauri/icons/icon.png" alt="Void Logo" width="120">

# Void Launcher (ng-branch)
### New way to play minecraft.


## About
Void Launcher - native and web view rust launcher that supports almost everything that you need: 
- Instances - for easy use and better experience.
- All popular modloaders - Fabric/Forge/Neoforge/Quitl is already from box.
- Clear UI - nothing unnecessery.
- Native - no more huge chunks of RAM.
- Quick and Fast - wastes no time.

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

Note: the out binary will be langing in `src-tauri/target/release/void-launcher.exe`.


## License

Custom EULA in [LICENSE](LICENSE) — read it before using, obviously.
The original GPLv3 text is kept in [LICENSE-GPL.txt](LICENSE-GPL.txt).

Void Launcher is an independent project and is not affiliated with,
endorsed by, or sponsored by Mojang Studios or Microsoft.
