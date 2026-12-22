//! Puts the icon and version details on the .exe.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../assets/icon.ico");

    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        res.set("ProductName", "RustyAnalyzer");
        res.set("FileDescription", "RustyAnalyzer");
        res.set("CompanyName", "V037");
        res.set("LegalCopyright", "MIT License");
        res.compile().expect("compile the Windows resources (needs rc.exe from the Windows SDK)");
    }
}
