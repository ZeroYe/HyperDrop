# Third-Party Notices

HyperDrop includes pure-Rust protocol definitions, framing codecs, and core interoperability components adapted from the following MIT-licensed open-source projects:

## ZeroFormStudio/HyperClix
- Repository: https://github.com/ZeroFormStudio/HyperClix
- License: MIT License
- Copyright (c) 2026 linglitel

## Aurum807/mi-hyperconnect-lite
- Repository: https://github.com/Aurum807/mi-hyperconnect-lite
- License: MIT License
- Copyright (c) 2026 Aurum807

Key adaptations in HyperDrop (Windows x64 Edition):
- Standalone pure-Rust RustCrypto transport (`aes-gcm`, `p256`, `ecdsa`, `x509-cert`, `der`, `sha1`, `sha2`, `hkdf`, `subtle`) with zero OpenSSL or proprietary Xiaomi binaries.
- Native GPUI + `gpui-kit` desktop frontend (`crates/app`) with vector device radar, standalone quick-send window, cancellable transfers, Windows COM firewall auto-configuration, cloud PC management, async log diagnostics, embedded multi-DPI Win32 icons, and daemon IPC lifecycle management.

## skywind3000/kcp
- Vendored under `crates/core/vendor/kcp/` (`ikcp.c`, `ikcp.h`)
- License: MIT License

## Cisco OpenH264 (`openh264` / `openh264-sys2`)
- Used exclusively by the optional standalone `hyperdrop-mirror` extension plugin for pure software H.264 decoding.
- License: BSD-2-Clause License

## Symphonia (`symphonia` / `symphonia-codec-aac`)
- Used exclusively by the optional standalone `hyperdrop-mirror` extension plugin for pure-Rust ADTS AAC-LC audio decoding.
- Repository: https://github.com/pdeljanov/Symphonia
- License: Mozilla Public License 2.0 (MPL-2.0)

No proprietary Xiaomi binaries, DLLs, SDKs, or copyrighted brand assets are included in this repository or its release packages.
