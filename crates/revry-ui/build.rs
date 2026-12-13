fn main() {
    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icons/revry.ico");
        res.set("ProductName", "Revry");
        res.set("FileDescription", "Revry — Hardware-accelerated replay buffer");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource failed: {e}");
        }
    }
}
