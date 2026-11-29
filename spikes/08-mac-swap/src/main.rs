// Spike 08: do the Mac mechanisms for swapping rule lists and scripts work? See README.md.
mod fixture;
mod mac;
mod selftest;

use tauri::window::WindowBuilder;

fn main() {
    if !std::env::args().any(|a| a == "--selftest") {
        eprintln!("usage: ./run.sh --selftest");
        std::process::exit(2);
    }
    let fx = fixture::start();
    tauri::Builder::default()
        .setup(move |app| {
            WindowBuilder::new(app, "main").title("Spike 08").inner_size(900.0, 600.0).build()?;
            let p = fx.port;
            let block = r#"{"trigger":{"url-filter":"/ads/"},"action":{"type":"block"}}"#;
            let allow1 = r#"{"trigger":{"url-filter":"/ads/banner\\.js\\?allow=1"},"action":{"type":"ignore-previous-rules"}}"#;
            let top = format!(
                r#"{{"trigger":{{"url-filter":".*","if-top-url":["http://localhost:{p}/"]}},"action":{{"type":"ignore-previous-rules"}}}}"#
            );
            mac::compile_lists(&[
                ("block", format!("[{block}]")),
                ("exc", format!("[{block},{allow1}]")),
                ("top", format!("[{block},{top}]")),
            ]);
            selftest::spawn(app.handle().clone(), fx.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the app");
}
