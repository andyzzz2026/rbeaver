fn main() {
    println!("cargo:rerun-if-changed=assets/rbeaver.ico");
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rbeaver.ico");
        res.set("ProductName", "RBeaver");
        res.set("FileDescription", "RBeaver — Native Database IDE");
        res.set("OriginalFilename", "rbeaver.exe");
        res.set("LegalCopyright", "MIT OR Apache-2.0");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resources: {err}");
        }
    }
}
