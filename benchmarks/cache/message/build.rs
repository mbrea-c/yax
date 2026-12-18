fn main() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=../name.txt");
    std::fs::copy("../name.txt", out.join("name.txt")).unwrap();
}
