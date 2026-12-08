//! Proves that default features of `jz-plugin-common` compile ZERO admin-plane
//! routes or admin slot names into the resulting binary artifacts.

#[cfg(not(feature = "admin-plane"))]
#[test]
fn default_features_compile_zero_admin_routes_or_slot_names() {
    // Reference all user-plane public modules so their symbols/strings are linked.
    let _ = jz_plugin_common::machine::os_name();
    let _ = jz_plugin_common::pair::SUPPORTED_PAIR_PRODUCTS.len();
    let _ = jz_plugin_common::pair_runner::DEFAULT_WAIT_SECONDS;

    // Decode forbidden needles from XOR-obfuscated bytes so the test binary
    // itself never places those ASCII sequences into `.rodata`.
    let decode = |encoded: &[u8]| -> Vec<u8> { encoded.iter().map(|b| b ^ 0x5A).collect() };
    // "/v1/admin/" ^ 0x5A
    let admin_route = decode(&[
        0x75, 0x2C, 0x6B, 0x75, 0x3B, 0x3E, 0x37, 0x33, 0x34, 0x75,
    ]);
    // "admin.json" ^ 0x5A
    let admin_slot = decode(&[
        0x3B, 0x3E, 0x37, 0x33, 0x34, 0x74, 0x30, 0x29, 0x35, 0x34,
    ]);
    assert_eq!(admin_route.len(), 10);
    assert_eq!(admin_slot.len(), 10);

    let mut artifacts = vec![std::env::current_exe().expect("current_exe")];
    if let Some(bin) = option_env!("CARGO_BIN_EXE_jz-input-form") {
        artifacts.push(std::path::PathBuf::from(bin));
    }

    for artifact in artifacts {
        let bytes = std::fs::read(&artifact)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", artifact.display()));
        for needle in [&admin_route, &admin_slot] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_slice()),
                "default-feature artifact {} leaked forbidden admin bytes (len={})",
                artifact.display(),
                needle.len()
            );
        }
    }
}
