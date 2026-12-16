fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rustsec.ico");
        res.set("ProductName", "Rustsec");
        res.set(
            "FileDescription",
            "Rustsec — Zero-VPN Low-Latency Remote Gaming & Desktop",
        );
        if let Err(e) = res.compile() {
            println!("cargo:warning=failed to embed Windows icon resource: {e}");
        }
    }
}
