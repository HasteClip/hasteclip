//! Games and apps capture's view of the screen: the apps with a window
//! (and whether a window layer of each can record its sound, beside the
//! apps an app source can record), the app in front, and what the window
//! queries cost.
//! `cargo run --release -p capture --example windowed_apps`
fn main() {
    let t = std::time::Instant::now();
    let apps = capture::list_windowed_apps();
    println!("{} windowed apps in {:?}", apps.len(), t.elapsed());
    for a in &apps {
        println!("  {} — {} (sound: {})", a.name, a.id, capture::window_sound(&a.id));
    }
    let sound = capture::list_apps();
    println!("{} apps an app source can record:", sound.len());
    for a in &sound {
        let window = apps.iter().any(|w| w.id.eq_ignore_ascii_case(&a.id));
        println!("  {} — {}{}", a.name, a.id, if window { " (a windowed app's)" } else { "" });
    }
    let t = std::time::Instant::now();
    for _ in 0..100 {
        let _ = capture::foreground_exe();
    }
    println!("front: {:?}, {:?} per call", capture::foreground_exe(), t.elapsed() / 100);
    for (app, ac) in capture::running_anticheat_apps() {
        println!("anti-cheat: {} ({}) uses {ac}", app.name, app.id);
    }
    #[cfg(target_os = "macos")]
    capture::mac::bench_windows();
}
