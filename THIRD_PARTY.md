# Sources and acknowledgements

Stremio Rune is an independent Linux client. Stremio and its logo belong to their owners. The application uses Stremio's public protocols, libraries and interface assets. It does not bundle an account, a catalog of streams, an add-on subscription or a browser.

The [MIT License](LICENSE.md) covers the original code and documentation in this repository. The licenses below apply to third-party material. The default executable embeds the Stremio Web assets. When redistributing that combined build, follow [GPL version 2](licenses/Stremio-Web.txt), including its corresponding source requirements, and keep the other applicable notices.

## Native runtime

- [Rune](https://github.com/anomalyco/rune/tree/d1bc8097ac0fc9231a1e20c6ba032f9107046232) and its pinned renderer and windowing patches use the same revision as [OpenCode Rune](https://github.com/anomalyco/opencode-rune). The Rune MIT notice is in [licenses/Rune.txt](licenses/Rune.txt).
- [Stremio Core](https://github.com/Stremio/stremio-core/tree/d3bb18ea5808e15cd8abf397817c5f32d31ef3f1) supplies the models, account and add-on protocol. Its MIT notice is in [licenses/Stremio-Core.txt](licenses/Stremio-Core.txt).
- The native player dynamically links to the system [libmpv](https://github.com/mpv-player/mpv). Playback support and available codecs depend on the installed build. GPU playback uses system EGL and GBM with [DMA-BUF import](https://registry.khronos.org/EGL/extensions/EXT/EGL_EXT_image_dma_buf_import_modifiers.txt) and [Wayland color management](https://wayland.app/protocols/color-management-v1). Dolby Vision conversion and optional Vulkan tone mapping use the system [FFmpeg libplacebo filter](https://ffmpeg.org/ffmpeg-filters.html#libplacebo). Software tone mapping uses [zscale](https://ffmpeg.org/ffmpeg-filters.html#zscale) and [tonemap](https://ffmpeg.org/ffmpeg-filters.html#tonemap).
- The archive contains a list of the Rust library dependencies and their available license notices. The source checkout pins the dependency versions in Cargo.lock.

## Interface

- [Stremio Web 6.2.0](https://github.com/Stremio/stremio-web/tree/a3ce992e32a6317be6e6cfb4269fe4dc108016b6), copyright © 2017–2026 Smart Code OOD, supplies the interface images in `assets/images/` and the language names in `assets/languages.json`. See the [GPL version 2 license](licenses/Stremio-Web.txt). The subtitle preview has a separate credit below. The two background SVGs use normalized line endings. The language data was reformatted for this client.
- [Stremio Icons](https://github.com/Stremio/stremio-icons) by Smart Code Ltd. supplies the SVGs. The set matches [5.18.0](https://github.com/Stremio/stremio-icons/tree/943899a356eb220da2141ab5a9057da7283d3020) where available. Additional device icons come from 5.21.0. See [licenses/Stremio-Icons.txt](licenses/Stremio-Icons.txt).
- [Stremio Translations](https://github.com/Stremio/stremio-translations/tree/792d3a36efb7f5eaa550d4c18451f139075e8559) and its community translators provided the strings in `assets/interface.json`. The [translation tool](tools/translations.py) selects and reorganizes labels from the revision used by Stremio Web. Missing strings fall back to English.
- [Plus Jakarta Sans](https://github.com/tokotype/PlusJakartaSans), copyright 2020 The Plus Jakarta Sans Project Authors, uses the SIL Open Font License 1.1. The license is in assets/OFL.txt in the checkout and licenses/OFL.txt in the archive.
- The README uses the Stremio Web symbol and the [Rune logo](https://github.com/anomalyco/rune/blob/d1bc8097ac0fc9231a1e20c6ba032f9107046232/site/public/favicon.svg). Cinemeta supplied the catalog artwork and *Arcane* episode images in the screenshots. The artwork belongs to its respective owners.
- The player screenshot and subtitle preview show frames from [Big Buck Bunny](https://peach.blender.org/), © 2008 Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). See [the subtitle preview attribution](licenses/subtitles_preview.txt).

## Streaming companion

The local Linux build includes the [official desktop server script, version 4.21.1](https://dl.strem.io/server/v4.21.1/desktop/server.js) used by [Stremio Service](https://github.com/Stremio/stremio-service). The client starts the unmodified script in a separate process. It uses the [Node.js 24.24.0 Linux x64 distribution](https://nodejs.org/dist/v24.24.0/). The distribution’s license and third-party notices accompany the binary in `stremio-service/LICENSE-node.txt`. Runtime downloads use the following SHA-256 digests.

| File | SHA-256 |
| --- | --- |
| `server.js` | `405eb494d6708406a30e716c3cfb5abae7a5e9c7a8b79446d64c3f821385930f` |
| `node-v24.24.0-linux-x64.tar.xz` | `e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17` |
| `node` | `33a44002e9325102d5c6b62ded489d780fa5de598991538bc3c83187718ce48f` |
