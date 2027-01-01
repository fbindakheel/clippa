#![windows_subsystem = "windows"]
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.first().is_some_and(|s| s == "--clipboard-helper") {
        std::process::exit(clippa::clipboard::helper_main(a.get(1).map_or("", |s| s)));
    }
}
