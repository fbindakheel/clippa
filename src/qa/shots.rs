//! Renders every screen to PNG files for visual review.
use clippa::config::{Config, ThemeChoice};
use clippa::editor::{Editor, Shape, Tool};
use clippa::gfx::*;
use clippa::host::snapshot;
use clippa::image::Image;
use clippa::settings::Settings;
use clippa::{codec, history::History};
use std::path::Path;

pub fn sample() -> Image {
    let (w, h) = (1200, 720);
    let mut i = Image::new(w, h);
    i.fill(i.bounds(), [250, 249, 248, 255]);
    flatten(&i, |p| {
        let ink = Color::hex(0x202024);
        p.rect(rf(0.0, 0.0, 1200.0, 64.0), Color::hex(0x1F2937));
        p.text("Northwind Orders", rf(28.0, 0.0, 400.0, 64.0), 22.0, SEMIBOLD, Color::hex(0xFFFFFF), Align::Left);
        for (n, (a, b, c)) in [
            ("Invoice 4471", "Ada Lovelace", "$1,240.00"),
            ("Invoice 4472", "Alan Turing", "$310.50"),
            ("Invoice 4473", "Grace Hopper", "$98.20"),
            ("Invoice 4474", "Edsger Dijkstra", "$4,005.00"),
            ("Card number", "4111 1111 1111 1111", "sample"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 110.0 + n as f32 * 84.0;
            p.rrect(rf(28.0, y, 1144.0, 70.0), 8.0, Color::hex(0xFFFFFF));
            p.outline(rf(28.0, y, 1144.0, 70.0), 8.0, Color::hex(0xDADAE0), 1.0);
            p.text(a, rf(52.0, y, 260.0, 70.0), 18.0, SEMIBOLD, ink, Align::Left);
            p.text(b, rf(360.0, y, 400.0, 70.0), 18.0, REGULAR, ink, Align::Left);
            p.text(c, rf(860.0, y, 280.0, 70.0), 18.0, REGULAR, ink, Align::Right);
        }
    })
    .unwrap()
}
pub fn run(dir: &str) -> i32 {
    let dir = Path::new(dir);
    std::fs::create_dir_all(dir).unwrap();
    codec::com_init();
    let save =
        |n: &str, i: Image| std::fs::write(dir.join(format!("{n}.png")), codec::encode_png(&i, true).unwrap()).unwrap();
    for (tn, theme) in [("dark", ThemeChoice::Dark), ("light", ThemeChoice::Light)] {
        let cfg = Config { theme, history: true, auto_save: true, ..Default::default() };
        for (i, n) in [
            "general",
            "capture",
            "shortcuts",
            "clipboard",
            "editor",
            "history",
            "appearance",
            "performance",
            "diagnostics",
            "about",
        ]
        .into_iter()
        .enumerate()
        {
            if tn == "light" && !matches!(n, "general" | "shortcuts") {
                continue;
            }
            save(
                &format!("settings-{tn}-{n}"),
                snapshot(&mut Settings::new(cfg.clone(), i), (940.0, 660.0), 1.0, (-9.0, -9.0)).unwrap(),
            );
        }
        let s = |tool, pts: &[(f32, f32)], c: u32, w: f32, text: &str, num| Shape {
            tool,
            pts: pts.to_vec(),
            color: Color::hex(c),
            w,
            text: text.into(),
            num,
        };
        let shapes = vec![
            s(Tool::Rect, &[(40.0, 200.0), (560.0, 260.0)], 0xE5484D, 4.0, "", 0),
            s(Tool::Arrow, &[(760.0, 330.0), (600.0, 245.0)], 0xE5484D, 5.0, "", 0),
            s(Tool::Text, &[(770.0, 318.0)], 0xE5484D, 4.0, "Check this total", 0),
            s(Tool::Highlight, &[(1020.0, 398.0), (1140.0, 398.0)], 0xFFD60A, 5.0, "", 0),
            s(Tool::Marker, &[(40.0, 110.0)], 0x3E8BFF, 4.0, "", 1),
            s(Tool::Marker, &[(40.0, 360.0)], 0x3E8BFF, 4.0, "", 2),
            s(Tool::Ellipse, &[(340.0, 110.0), (520.0, 180.0)], 0x30A46C, 3.0, "", 0),
            s(Tool::Blur, &[(350.0, 285.0), (530.0, 340.0)], 0, 5.0, "", 0),
            s(Tool::Pixelate, &[(350.0, 370.0), (530.0, 425.0)], 0, 5.0, "", 0),
            s(Tool::Redact, &[(350.0, 455.0), (580.0, 505.0)], 0x000000, 4.0, "", 0),
            s(
                Tool::Pen,
                &[(700.0, 600.0), (740.0, 570.0), (780.0, 620.0), (820.0, 570.0), (860.0, 620.0), (900.0, 580.0)],
                0x8E4EC6,
                5.0,
                "",
                0,
            ),
        ];
        let img = sample();
        save(
            &format!("editor-{tn}"),
            snapshot(
                &mut Editor::new(&cfg, &img, None).demo(shapes.clone(), Tool::Arrow),
                (1120.0, 740.0),
                1.0,
                (-9.0, -9.0),
            )
            .unwrap(),
        );
        if tn == "dark" {
            save("editor-export", clippa::editor::export(&img, &shapes).unwrap());
            save(
                "editor-dark-150",
                snapshot(
                    &mut Editor::new(&cfg, &img, None).demo(shapes, Tool::Text),
                    (900.0, 480.0),
                    1.5,
                    (-9.0, -9.0),
                )
                .unwrap(),
            );
            save(
                "history-empty",
                snapshot(&mut History::new(Config { theme, ..Default::default() }), (980.0, 660.0), 1.0, (-9.0, -9.0))
                    .unwrap(),
            );
        }
        use clippa::clipboard::{Report, Status};
        let rep = |status, holder: Option<&str>| Report {
            status,
            attempts: 1,
            holder: holder.map(String::from),
            held_us: 0,
            total_us: 0,
            hresult: 0,
        };
        for (n, r) in [
            ("ok", rep(Status::Ok, None)),
            ("busy", rep(Status::Busy, Some("EXCEL.EXE"))),
            ("newer", rep(Status::Superseded, None)),
            ("hung", rep(Status::OwnerHung, Some("SnippingTool.exe"))),
        ] {
            save(
                &format!("toast-{tn}-{n}"),
                snapshot(&mut *clippa::toast::preview_view(&cfg, &img, r), (392.0, 112.0), 1.5, (-9.0, -9.0)).unwrap(),
            );
        }
    }
    println!("screens written to {}", dir.display());
    0
}
