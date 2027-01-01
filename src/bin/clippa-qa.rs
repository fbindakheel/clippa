//! Developer-only measurement and regression harness. Not shipped.
//! Clipboard suites run on a private window station, which has its own clipboard, so the
//! clipboard of the signed-in user is never read or written.
#[path = "../qa/clip.rs"]
mod clip;
#[path = "../qa/cap.rs"]
mod cap;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let s: Vec<&str> = a.iter().map(|s| s.as_str()).collect();
    let code = match s.as_slice() {
        ["clip", rest @ ..] => clip::launch(rest),
        ["clip-inner", out, rest @ ..] => clip::inner(out, rest),
        ["actor", rest @ ..] => clip::actor(rest),
        ["capture-bench"] => cap::bench(),
        ["capture-soak", n] => cap::soak(n.parse().unwrap()),
        _ => {
            eprintln!("usage: clippa-qa clip <all|alternate N|contention|faults|formats|hung>");
            2
        }
    };
    std::process::exit(code);
}
