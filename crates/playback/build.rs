//! Links the system libmpv found through pkg-config.

fn main() {
    // Client API 2.3 (mpv 0.38) supports playlist entry IDs in loadfile replies.
    if let Err(err) = pkg_config::Config::new()
        .atleast_version("2.3")
        .probe("mpv")
    {
        panic!("libmpv >= 2.3 not found via pkg-config (install mpv development files): {err}");
    }
}
