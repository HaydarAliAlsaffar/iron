// Spike 10: non-persistent store and hidden-page speed. See README.md. Throwaway research code.
mod fixture;
mod mac;
mod selftest;

use tauri::window::WindowBuilder;

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if !["--all", "--crash", "--restart", "--dprep"].contains(&mode.as_str()) {
        eprintln!("usage: ./run.sh --all (the other modes, --crash and --restart, are used by run.sh)");
        std::process::exit(2);
    }
    let fx = fixture::start();
    tauri::Builder::default()
        .setup(move |app| {
            // No Dock icon, never the active app: nothing here can take focus.
            app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
            // "hid": never shown. "off": shown but borderless and far off screen (only for comparison lines).
            WindowBuilder::new(app, "hid").title("Spike 10 hid").inner_size(900.0, 600.0).visible(false).focused(false).build()?;
            WindowBuilder::new(app, "off").title("Spike 10 off").inner_size(900.0, 600.0).decorations(false).position(-20000.0, -20000.0).focused(false).build()?;
            mac::watch_gestures();
            let p = fx.port;
            // The one-host list of check j: block everything, then let the granted host (A) through.
            mac::compile_list("one", &format!(r#"[{{"trigger":{{"url-filter":".*"}},"action":{{"type":"block"}}}},{{"trigger":{{"url-filter":"^http://127\\.0\\.0\\.1:{p}/"}},"action":{{"type":"ignore-previous-rules"}}}}]"#));
            mac::compile_list("blk", r#"[{"trigger":{"url-filter":"/blockme"},"action":{"type":"block"}}]"#);
            mac::compile_list("tp", r#"[{"trigger":{"url-filter":".*","load-type":["third-party"]},"action":{"type":"block"}}]"#);
            selftest::spawn(app.handle().clone(), fx.clone(), mode.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the app");
}
