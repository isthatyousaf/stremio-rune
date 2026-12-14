<p align="center">
  <img src="assets/images/stremio_symbol.png" width="56" align="middle" alt="Stremio">
  &nbsp;&nbsp;×&nbsp;
  <img src="docs/images/rune.svg" width="64" align="middle" alt="Rune">
</p>

<h1 align="center">Stremio Rune</h1>

<p align="center">
  A native Stremio client for Linux, built with <a href="https://github.com/anomalyco/rune">Rune</a> and libmpv.<br>
  Sign in to use your add-ons, browse your library, and resume playback across devices.
</p>

<p align="center">
  <a href="#build-and-run">Build and run</a> &nbsp;·&nbsp;
  <a href="REFERENCE.md">Linux reference</a> &nbsp;·&nbsp;
  <a href="TESTING.md">Testing</a>
</p>

[![Stremio Rune Board showing popular movies and series](docs/images/board.webp)](docs/images/board.webp)

## Build and run

On x86-64 Linux, install Rust 1.99 or later and the [build dependencies](REFERENCE.md#requirements). The app runs on Wayland and X11.

`tools/prepare-runtime` downloads and verifies Stremio Service and Node.js. Skip that command if you already run Stremio Service.

```sh
git clone https://github.com/isthatyousaf/stremio-rune.git
cd stremio-rune
cargo build --release --locked
tools/prepare-runtime target/release
./target/release/stremio-rune
```

If you have the [Linux archive](REFERENCE.md#linux-archive), run `./stremio-rune` from the extracted folder. For a desktop launcher, run `./install.sh` there.

## Use your Stremio add-ons

The app opens as a guest. To stay signed in between launches, unlock your [desktop keyring](REFERENCE.md#account-and-profiles).

1. Open the avatar menu in the upper right.
2. Select **Log in / Sign up**. Sign in to Stremio.
3. If prompted, select your profile.
4. Open **Addons**. Check **Installed** for your configured add-ons.

To add another provider, paste its manifest URL into **Search or paste link**. Review the permissions before you select **Install**.

## Play a video

Open a title on the **Board**. For a series, select an episode. Choose a stream from your add-ons.

<p align="center">
  <a href="docs/images/episodes.webp"><img src="docs/images/episodes.webp" width="49%" alt="Arcane episode list for season one"></a>
  <a href="docs/images/player.webp"><img src="docs/images/player.webp" width="49%" alt="Big Buck Bunny playing with the video controls visible"></a>
</p>

Press **Ctrl+O** to open a local file. During playback, press **Shift+I** to check the decoder, GPU, and [HDR output](REFERENCE.md#video-and-hdr).

## License

Stremio Rune is an independent project. The [MIT License](LICENSE.md) covers the original code and documentation. The default build includes [Stremio Web assets under GPLv2](licenses/Stremio-Web.txt). See the [third-party notices](THIRD_PARTY.md).
