//! Let libtest and nextest mark database-only tests ignored when the server is optional.
fn main() {
    const URL: &str = "STONETREAD_TEST_MYSQL_URL";
    const REQUIRED: &str = "STONETREAD_REQUIRE_MYSQL";
    println!("cargo::rustc-check-cfg=cfg(stonetread_test_mysql)");
    println!("cargo::rerun-if-env-changed={URL}");
    println!("cargo::rerun-if-env-changed={REQUIRED}");
    if std::env::var_os(URL).is_some_and(|value| !value.is_empty())
        || std::env::var_os(REQUIRED).is_some()
    {
        println!("cargo::rustc-cfg=stonetread_test_mysql");
    }
}
