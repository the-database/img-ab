//! Runs the self-update against a server: `IMG_AB_UPDATE_URL=<repo url>
//! cargo run --release --example update_smoke`. The example replaces its own
//! executable with the release's, as the app would.

#[allow(dead_code)]
#[path = "../src/update.rs"]
mod update;

fn main() {
    let u = update::check().expect("check failed").expect("no newer release found");
    println!("found {} at {}", u.version, u.download_url);
    update::apply(&u).expect("apply failed");
    println!("replaced {}", std::env::current_exe().unwrap().display());
}
