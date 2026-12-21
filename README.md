<img width="1740" height="544" alt="изображение" src="https://github.com/user-attachments/assets/b39e5c12-3d72-4b98-a638-a9588863da10" />

# ScaleDeck
<img width="460" height="447" alt="изображение" src="https://github.com/user-attachments/assets/c6382dda-af07-4e89-b4c9-d8c1775ef287" />


**An open-source GPU upscaler and experimental frame generator for Windows.**

ScaleDeck captures a selected window with Windows Graphics Capture and processes it through a Direct3D 11 rendering pipeline. The desktop app is built with Rust and `egui`.

## Features

- **Upscaling modes:** `Bilinear` and `Sharp CAS` (Contrast Adaptive Sharpening), with real-time sharpness control and `Keep Aspect Ratio`.
- **Experimental frame generation (`x2`):** motion-compensated HLSL interpolation with static HUD protection and scene-change fallback.
- **Built-in FPS overlay:** a compact, real-time `INPUT -> OUTPUT FPS` counter rendered over the final frame.
- **Modular architecture:** capture and rendering live in `scaledeck_core.dll`, exposed to the app through a C ABI.
- **Global hotkeys:** toggle the overlay with `Ctrl + Alt + S` or `F10`.
- **Persistent settings:** the app automatically saves and loads its options from `scaledeck_config.json` beside the executable.
- **FPS limit and sync controls:** configure the output limit and VSync from the app.

## Download and install

1. Open the [GitHub Releases](../../releases) page and download `ScaleDeck-win64.zip`.
2. Extract `scaledeck.exe` and `scaledeck_core.dll` into the same folder.
3. Run `scaledeck.exe`, select a target window, and start scaling.

The executable and DLL must remain together because the app loads the rendering engine from the DLL at runtime. Your settings file is created beside them when you change options.

## Build from source

Install stable Rust and the Windows build tools, then run:

```powershell
cargo build --release
```

The build outputs `target/release/scaledeck.exe` and `target/release/scaledeck_core.dll`.

## Capture and privacy

ScaleDeck uses the official Windows Graphics Capture API to capture the selected window. It does not inject code into game processes or modify their memory.

## License

ScaleDeck is available under the [MIT License](LICENSE).

## Кратко по-русски

ScaleDeck — открытый GPU-апскейлер для Windows с экспериментальной генерацией кадров x2 и встроенным FPS HUD. Скачайте `ScaleDeck-win64.zip` из Releases, распакуйте EXE и DLL в одну папку и запустите приложение. Захват выполняется через официальный Windows Graphics Capture API, без внедрения в процессы игр.
