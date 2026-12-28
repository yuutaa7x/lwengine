//! `lwe-core` build hook: track release-version environment variables so
//! changing `LWE_VERSION`/`LWE_RELEASE_TAG` rebuilds the embedded constants.
fn main() {
    println!("cargo:rerun-if-env-changed=LWE_VERSION");
    println!("cargo:rerun-if-env-changed=LWE_RELEASE_TAG");
}
