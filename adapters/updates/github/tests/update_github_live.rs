use terminal_update::UpdateCatalog;
use terminal_update_github::GithubCatalog;

/// Explicit opt-in only: public, unauthenticated, fixed HTTPS repository.
#[test]
#[ignore = "requires direct public GitHub HTTPS access; opt in explicitly"]
fn public_terminal_releases_read_only() {
    let mut catalog = GithubCatalog::default();
    let releases = catalog.releases(&()).expect("public release listing");
    eprintln!("Public Terminal releases read: {}", releases.len());
}
