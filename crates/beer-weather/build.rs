//! Compiles `src/guard.c`, the guarded calls into the game: Rust cannot catch a Windows structured
//! exception itself, so these few functions are C (MSVC `__try` / `__except`).

fn main() {
    println!("cargo:rerun-if-changed=src/guard.c");
    cc::Build::new().file("src/guard.c").compile("beer_weather_guard");
}
