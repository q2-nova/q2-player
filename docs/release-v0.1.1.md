# Q2 Nova v0.1.1

This release is for the Shanling Q2 running stock V1.32. The installed device
reports V0.15. Start with the [installation, first listen and stock recovery
guide](https://github.com/q2-nova/q2-player/blob/v0.1.1/docs/install.md) and the
[setup guide](https://github.com/q2-nova/q2-player/blob/v0.1.1/docs/setup.md).

Q2 Nova provides a wheel-controlled player for music and audiobooks, including
files on your microSD card. Navidrome and Audiobookshelf are optional.

## Highlights

- Faster cold boot across the kernel, OS init, and player startup:
  - LZ4-compressed root filesystem (`lz4-128k`) and Zstd-compressed kernel (`xImage`)
  - Minimal bootstrap init, clean static boot emblem, and two-stage startup read-ahead
  - Cold-section packing (`.q2cold`) and parallelized `q2nd` startup for faster first frame
  - Faster cold Wi-Fi association (deferred `tsrsd` startup, persistent `wpa_supplicant` and `udhcpc` lease reuse, reduced SDIO/firmware overhead)
- Inline Now Playing controls, Hold Return home action, double-Center screen off, and ALSA pause fix
- Progressive download retry backoff after suspend or transient connection drops

## Downloads and corresponding source

Get the installable `update.tar` and `SHA256SUMS` from the
[stable release](https://github.com/q2-nova/q2-player/releases/tag/v0.1.1).
The release also provides the corresponding player source, radio source and
relink materials, debug symbols and the build receipt for the download.
`player-source.tar.gz` includes the libopenaptx license and relink
instructions (see also the
[libopenaptx relink guide](https://github.com/q2-nova/q2-player/blob/v0.1.1/docs/relink.md)).
`stock-radio-source.tar.gz` contains the Wi-Fi driver and tools sources,
notices and build instructions. The stock image includes the pinned RTL8733BS
Bluetooth controller firmware and its provenance notice.

The [matching Q2 OS release](https://github.com/q2-nova/q2-os/releases/tag/v0.1.1-rc.1)
provides Buildroot corresponding source and notices in
`buildroot-legal-info.tar.gz`, paired with the
[matching Linux kernel source](https://github.com/q2-nova/linux/tree/3c6fd79ecf7ab5f6aa0421f50ca012bc174e00f1).
Keep the Shanling V1.32 ZIP and a card reader available before installing.
