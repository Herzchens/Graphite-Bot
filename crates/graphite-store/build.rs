//! `sqlx::migrate!` embeds the SQL files, but Cargo does not notice a new one by itself.

fn main() {
    println!("cargo:rerun-if-changed=../../migrations");
}
