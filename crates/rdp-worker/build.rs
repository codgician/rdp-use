fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_freerdp3)");
    println!("cargo:rerun-if-changed=src/freerdp_shim.c");

    let mut freerdp = pkg_config::Config::new();
    // 3.34.0 puts the fields of the key's thumbprint in the wrong order, and Windows then refuses
    // the sign-in with 0xC0048557: https://github.com/FreeRDP/FreeRDP/pull/14368
    freerdp.atleast_version("3.34.2").cargo_metadata(false);
    let Ok(rdp) = freerdp.probe("freerdp3") else {
        return;
    };
    let mut client = pkg_config::Config::new();
    client.atleast_version("3.34.2").cargo_metadata(false);
    let Ok(rdp_client) = client.probe("freerdp-client3") else {
        return;
    };
    let mut winpr = pkg_config::Config::new();
    let Ok(win) = winpr.cargo_metadata(false).probe("winpr3") else {
        return;
    };

    cc::Build::new()
        .file("src/freerdp_shim.c")
        .includes(
            rdp.include_paths
                .iter()
                .chain(&rdp_client.include_paths)
                .chain(&win.include_paths),
        )
        .flag_if_supported("-std=gnu11")
        .compile("rdp_shim");

    // Emit dependency linker flags after the shim's static archive.
    client
        .cargo_metadata(true)
        .probe("freerdp-client3")
        .unwrap();
    freerdp.cargo_metadata(true).probe("freerdp3").unwrap();
    winpr.cargo_metadata(true).probe("winpr3").unwrap();
    println!("cargo:rustc-cfg=has_freerdp3");
}
