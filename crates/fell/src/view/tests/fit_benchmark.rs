#[test]
#[ignore = "requires real font shaping in an isolated nested Wayland session"]
fn measure_fitted_line_cpu() {
    use gpui::{
        App, AppContext, Context, FontWeight, IntoElement, Render, TextStyle, Window,
        WindowOptions, div,
    };
    use std::hint::black_box;

    super::require_nested_wayland();

    struct Empty;
    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn cpu_nanos() -> u64 {
        let mut stamp = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: stamp points to writable timespec storage.
        let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut stamp) };
        assert_eq!(status, 0);
        stamp.tv_sec as u64 * 1_000_000_000 + stamp.tv_nsec as u64
    }

    crate::platform::application().run(|cx: &mut App| {
        let opening = cx.open_window(
            WindowOptions {
                show: false,
                ..WindowOptions::default()
            },
            |window, cx| {
                let style = TextStyle {
                    font_size: gpui::px(14.).into(),
                    ..window.text_style()
                };
                let snippets = [
                    "Thursday works for me. I’ll meet you at the pier.",
                    "On my way.",
                    "We have a room for the design review on Friday afternoon. Please send your notes.",
                    "Northfield Agricultural Research Station shared an updated copy of the October readings.",
                    "שלום, the updated plan includes the work from last week and the notes from Mira.",
                    "I’ll bring my family 👨‍👩‍👧 and some snacks for the volunteers after the afternoon shift.",
                ];
                let rows: Vec<_> = (0..20)
                    .map(|at| format!("#{at:02} {}", snippets[at % snippets.len()]))
                    .collect();
                let fit = |rows: &[String], width| {
                    for (index, row) in rows.iter().enumerate() {
                        let weight = if index % 3 == 0 { FontWeight::BOLD } else { FontWeight::NORMAL };
                        let _ = black_box(super::super::clip_shaped(
                            window,
                            &style,
                            black_box(row),
                            black_box(width),
                            weight,
                            None,
                        ));
                    }
                };

                const TRIALS: usize = 7;
                const PASSES: usize = 160;
                const NARROW: f32 = 112.;
                let clipped = super::super::clip_shaped(
                    window, &style, snippets[3], NARROW, FontWeight::NORMAL, None,
                )
                .expect("a shaped line");
                assert!(clipped.text.ends_with('…') && clipped.width > gpui::px(0.));

                let mut samples = [[0; TRIALS]; 3];
                fit(&rows, NARROW);
                for trial in 0..TRIALS {
                    // A new available width for each batch of already visible rows.
                    let start = cpu_nanos();
                    for pass in 0..PASSES {
                        let width = 80.0625 + (trial * PASSES + pass) as f32 * 0.125;
                        fit(&rows, width);
                    }
                    samples[0][trial] = cpu_nanos() - start;

                    fit(&rows, NARROW);
                    let start = cpu_nanos();
                    for _ in 0..PASSES {
                        fit(&rows, NARROW);
                    }
                    samples[1][trial] = cpu_nanos() - start;

                    // The list stays hidden while a different set of lines is fit.
                    // Only fitting its 20 returning rows contributes to this timer.
                    for pass in 0..PASSES {
                        let reader: Vec<_> = snippets
                            .iter()
                            .map(|text| format!("Message {pass}: {text}"))
                            .collect();
                        fit(&reader, 232.);
                        let start = cpu_nanos();
                        fit(&rows, NARROW);
                        samples[2][trial] += cpu_nanos() - start;
                    }
                }
                for (name, values) in ["cold-width", "warm-hit", "narrow-return"]
                    .into_iter()
                    .zip(samples)
                {
                    let nanos_per_batch = values.map(|total| total / PASSES as u64);
                    println!("fit-cpu {name} {nanos_per_batch:?}");
                }
                cx.new(|_| Empty)
            },
        );
        // Wait until the Wayland event loop starts before stopping it.
        cx.spawn(async move |cx| {
            opening.await.unwrap();
            cx.background_executor()
                .timer(std::time::Duration::from_millis(1))
                .await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
