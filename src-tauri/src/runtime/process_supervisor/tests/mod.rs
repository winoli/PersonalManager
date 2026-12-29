mod cancel;
mod fixture;
mod launch;
mod process;
mod streams;

#[test]
#[ignore = "process fixture helper; spawned by supervisor/job tests with PM_FIXTURE_MODE"]
fn fixture_entry() {
    let Ok(mode) = std::env::var("PM_FIXTURE_MODE") else {
        return;
    };
    fixture::run_fixture(&mode);
}
