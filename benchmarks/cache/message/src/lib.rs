pub fn message() -> String {
    let name = include_str!(concat!(env!("OUT_DIR"), "/name.txt"));
    serde_json::to_string(name.trim()).unwrap()
}
