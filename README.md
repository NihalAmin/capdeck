



![CapDeck: get more from your budget capture card](assets/banner.png)

# CapDeck

**Get more from your budget capture card.**

CapDeck is a small, fast capture card viewer for Windows, built in Rust. It shows your console on your PC with as little added delay as it can, and uses your graphics card to clean up and upscale the picture.

Budget cards often come with basic software, or none. CapDeck picks the best mode your card offers, uncompressed when possible, then sharpens the picture and scales it to fit your monitor.

https://github.com/user-attachments/assets/2bcf4935-b816-4ec4-9b71-8906aa93891f

## Download

1. Get the zip from the [latest release](https://github.com/NihalAmin/capdeck/releases/latest) and extract it.
2. Plug in your capture card and close any other program using it, such as OBS.
3. Run `capdeck.exe`. There is nothing to install.

It needs 64-bit Windows 10 or 11. The program isn't code-signed, so Windows may show a "Windows protected your PC" warning the first time. Settings are saved in `capdeck.ini` next to the program.

### Updates

CapDeck asks GitHub for a newer version when it starts. If there is one, the menu shows **Update available**, and nothing is installed until you click **Install and restart**. The download is checked against the SHA-256 checksum GitHub lists for it. Your settings stay, and the previous version is kept as `capdeck.old.exe`.

GitHub sees your IP address when CapDeck checks, as with any download. To turn this off, untick **Update > Check at startup**. Versions 0.1.0 and 0.1.1 don't have the updater, so they need one last manual update.

## Features

![A console game running in the CapDeck window, with its menus and live stats in the title bar](assets/main.jpg)

- **Upscaling:** FSR 1 (fast) or FSRCNNX, a small AI upscaler
- **Crisper at native size:** the upscalers can also run when the picture isn't enlarged, for sharpening with less grain
- **Picture cleanup:** sharpening, debanding and cleaner color edges
- **Picture controls:** brightness, contrast, gamma and saturation
- **Smoother fullscreen:** matches your monitor's refresh rate to the video, such as 120 Hz for 60 fps
- **Performance overlay:** shows what every step of a frame costs, in milliseconds
- **Quick volume:** turn the mouse wheel over the video to change it, or press M to mute
- **Screenshots:** press S to save the upscaled picture as a PNG in your Pictures folder
- **Simple menus:** change device, resolution, frame rate, format and audio while it runs
- **One-click updates:** tells you when there is a new version and installs it when you say so
- **Lightweight:** one program of about 0.7 MB, with nothing to install

**1080p shown at 1440p, zoomed in 3x.** FSR and FSRCNNX are shown with CapDeck's default sharpening and debanding. The original has neither. Hold Space while playing to compare on your own screen.

![The same game scene three times: the original is softer, while sign lettering and leaves are crisper with FSR and FSRCNNX](assets/upscalers.jpg)

## Measured performance

USB 3 capture card, uncompressed 1080p60, scaled to 1440p on a GTX 1650 Ti, with sharpening and debanding on:

| Step | FSR (default) | FSRCNNX |
|---|---|---|
| Capture card and USB | 16.4 ms | 16.1 ms |
| Added by CapDeck | 4.8 ms | 6.4 ms |

Measured in December 2026 with version 0.1.3. Each number is a half-second average, so expect small changes between readings. These times leave out your monitor's own delay and any processing inside the card.

To see these numbers on your own PC, turn on **View > Performance overlay**. Here it is on a 1440p screen with FSRCNNX:

![The performance overlay on top of a game, listing the time for each step: 16.06 ms for the capture card, 6.36 ms added by CapDeck](assets/overlay.jpg)

## Tested capture cards

| Card | Chip | Result |
|---|---|---|
| PiBOX India VC304D (VC-304D) | MacroSilicon MS2131 | Works: uncompressed 1080p60 over USB 3 |

Looking for PiBOX capture card software for Windows? CapDeck is a free viewer you can use instead of OBS when you only want to play. CapDeck isn't made by or connected with PiBOX.

Using another card? [Tell us how it works](https://github.com/NihalAmin/capdeck/issues/new/choose), so it can be added here.

## Good to know

- Upscaling makes the picture cleaner, but it can't restore detail your card never captured.
- FSRCNNX needs a reasonably capable graphics card. Use FSR on integrated graphics.
- CapDeck is a live viewer. It doesn't record or stream.
- It works with devices Windows sees as a standard video source. So far it has been tested with [one USB 3 card](#tested-capture-cards).
- Uncompressed 1080p60 needs a USB 3 card in a USB 3 port.

## Build

```
cargo build --release
```

Then run `target/release/capdeck.exe`. To pick a device by name, add part of it: `capdeck.exe elgato`.

## Contributing

Bug reports, ideas and pull requests are welcome. [Open an issue](https://github.com/NihalAmin/capdeck/issues/new/choose) and pick a form, or read [CONTRIBUTING.md](CONTRIBUTING.md) before sending a pull request. Reports from other capture cards are especially useful.

## Credits

The FSRCNNX shader comes from [Magpie](https://github.com/Blinue/Magpie) (GPLv3) and is based on [FSRCNNX](https://github.com/igv/FSRCNN-TensorFlow) by igv. FSR 1 is by AMD.
