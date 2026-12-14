// A stand-in for Chrome used by the Tauri smoke test. The smoke points
// LOCALAPPDATA at a throwaway folder whose Google\Chrome\Application holds
// this binary as chrome.exe, so the app's trusted-Chrome path launches it
// instead of a real browser. It records the one URL it was given — the
// sign-in handoff URL, capability fragment included — to the file
// NEXUS_FAKE_CHROME_URL_FILE names, and exits. It never does anything else.

fn main() {
    let url = std::env::args().nth(1).unwrap_or_default();
    if let Ok(path) = std::env::var("NEXUS_FAKE_CHROME_URL_FILE") {
        std::fs::write(path, url).expect("record the launched URL");
    }
}
