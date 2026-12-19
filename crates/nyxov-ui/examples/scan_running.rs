//! Print the running apps that the picker would list.
fn main() {
    let audio = nyxov_ui::pwapps::detect(true).unwrap_or_default();
    for a in nyxov_ui::running::scan(&nyxov_ui::running::ScanRoots::system(), &audio) {
        println!(
            "{:<24} {:<32} game={} sound={}",
            a.name, a.title, a.game, a.sound
        );
    }
}
