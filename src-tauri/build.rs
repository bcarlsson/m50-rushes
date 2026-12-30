fn main() {
    let c = ["cr3_isobmff.c", "cr3_meta.c", "cr3_crx_level0.c", "crawunpack.c"].map(|f| format!("../core/cr3/{f}"));
    cc::Build::new().include("../core/cr3").files(c).opt_level(3).warnings(false).compile("clip");
    let cpp = ["amaze", "rcd", "lmmse", "igv", "border"].map(|f| format!("../core/rtprocess/{f}.cc"));
    cc::Build::new()
        .cpp(true)
        .std("c++14")
        .files(cpp)
        .file("../core/debayer.cc")
        .opt_level(3)
        .flag("-fno-math-errno")
        .warnings(false)
        .compile("debayer");
    println!("cargo:rerun-if-changed=../core");
    tauri_build::build();
}
