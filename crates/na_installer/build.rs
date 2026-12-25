// Windows takes any program whose name says "install" or "setup", and that
// doesn't say otherwise in its manifest, for an installer that must run as
// administrator (it won't even start the tests without). This one asks for
// administrator rights itself, only where the game's folder needs them, so
// its manifest says it runs as whoever started it.
fn main() {
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTUAC:level='asInvoker' uiAccess='false'");
}
