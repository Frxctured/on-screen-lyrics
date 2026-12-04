// Bakes the Spicy Lyrics publishable key (SL_PK) into the binary, from the environment or the repo's .env file.
// The key is public by design; it lives in .env only so forks use their own. Without it the source is disabled.
fn main() {
    println!("cargo:rerun-if-changed=../.env");
    println!("cargo:rerun-if-env-changed=SL_PK");
    let from_file = || {
        let env = std::fs::read_to_string("../.env").ok()?;
        env.lines().find_map(|l| l.trim().strip_prefix("SL_PK=").map(|v| v.trim().trim_matches('"').to_string()))
    };
    let key = std::env::var("SL_PK").ok().filter(|k| !k.is_empty()).or_else(from_file).unwrap_or_default();
    // Never let the secret key end up in a shipped binary.
    assert!(!key.starts_with("sl_sk_"), "SL_PK holds a secret key; it must be the publishable sl_pk_ key");
    if key.is_empty() {
        println!("cargo:warning=no SL_PK key (env var or .env): this build skips Spicy Lyrics and gets fewer word-synced lyrics");
    }
    println!("cargo:rustc-env=SL_PK={key}");
}
