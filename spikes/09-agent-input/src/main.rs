// Spike 09: does the agent input design hold? See README.md. Throwaway research code.
mod fixture;
mod mac;
mod mcp;
mod selftest;

use tauri::window::WindowBuilder;

fn main() {
    if !std::env::args().any(|a| a == "--all" || a == "--web") {
        eprintln!("usage: ./run.sh --all (or --web: skip the claude runs)");
        std::process::exit(2);
    }
    let fx = fixture::start();
    tauri::Builder::default()
        .setup(move |app| {
            // No Dock icon, never the active app: nothing here can take focus.
            app.set_activation_policy(tauri::ActivationPolicy::Prohibited);
            // "hid": never shown (the selftest window). "off": shown, but far off screen and borderless.
            WindowBuilder::new(app, "hid").title("Spike 09 hid").inner_size(900.0, 600.0).visible(false).focused(false).build()?;
            WindowBuilder::new(app, "off").title("Spike 09 off").inner_size(900.0, 600.0).decorations(false).position(-20000.0, -20000.0).focused(false).build()?;
            mac::watch_gestures();
            // Check i: block everything, then let one granted host through (the plan's strict agent tab list).
            let p = fx.port;
            mac::compile_list(format!(
                r#"[{{"trigger":{{"url-filter":".*"}},"action":{{"type":"block"}}}},{{"trigger":{{"url-filter":"^http://127\\.0\\.0\\.1:{p}/"}},"action":{{"type":"ignore-previous-rules"}}}}]"#
            ));
            selftest::spawn(app.handle().clone(), fx.clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the app");
}
