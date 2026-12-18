# Q2 Nova v0.1.0

This release is for the Shanling Q2 running stock V1.32. The installed device
reports V0.14. Start with the [installation, first listen and stock recovery
guide](https://github.com/q2-nova/q2-player/blob/v0.1.0/docs/install.md) and the
[setup guide](https://github.com/q2-nova/q2-player/blob/v0.1.0/docs/setup.md).

Q2 Nova provides a wheel-controlled player for music and audiobooks, including
files on your microSD card. Navidrome and Audiobookshelf are optional.

## Highlights

- Local microSD music and M4B audiobook playback with offline library browsing
- Optional Navidrome music streaming, offline downloads, and Audiobookshelf sync
- Live internet radio streaming over HTTPS
- WPA2 and WPA3 (SAE) Wi-Fi with automatic NTP and hardware RTC clock sync
- Headless captive-portal sign-in helper with light local status UI
- Bluetooth audio playback with pinned RTL8733BS controller firmware
- Fast cold boot with immediate boot splash and low-power deep idle sleep

## Downloads and corresponding source

Get the installable `update.tar` and `SHA256SUMS` from the
[stable release](https://github.com/q2-nova/q2-player/releases/tag/v0.1.0).
The release also provides the corresponding player source, radio source and
relink materials, debug symbols and the build receipt for the download.
`player-source.tar.gz` includes the libopenaptx license and relink
instructions (see also the
[libopenaptx relink guide](https://github.com/q2-nova/q2-player/blob/v0.1.0/docs/relink.md)).
`stock-radio-source.tar.gz` contains the Wi-Fi driver and tools sources,
notices and build instructions. The stock image includes the pinned RTL8733BS
Bluetooth controller firmware and its provenance notice.

The [matching Q2 OS release](https://github.com/q2-nova/q2-os/releases/tag/v0.1.0-rc.7)
provides Buildroot corresponding source and notices in
`buildroot-legal-info.tar.gz`, paired with the
[matching Linux kernel source](https://github.com/q2-nova/linux/tree/a2f345f93601951b1fbd24297ce4d3ac60d7d3e7).
Keep the Shanling V1.32 ZIP and a card reader available before installing.
