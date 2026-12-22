fn main() {
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let js = std::fs::read_to_string(assets.join("collect-script.mjs")).expect("read collect-script.mjs");
    let body = js.split_once("export const collectScript = `").expect("collectScript marker").1;
    let body = body.rsplit_once("`;").expect("end of collectScript").0;
    // Decode the template literal's escapes into actual JavaScript text; do not regex-escape it.
    let mut decoded = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => decoded.push('\\'),
                Some('`') => decoded.push('`'),
                Some('$') => decoded.push('$'),
                Some('n') => decoded.push('\n'),
                Some('r') => decoded.push('\r'),
                Some('t') => decoded.push('\t'),
                Some(other) => panic!("unsupported escape in collect script: {other:?}"),
                None => panic!("incomplete escape in collect script"),
            }
        } else { decoded.push(ch); }
    }
    println!("cargo:rustc-env=COLLECT_SCRIPT_JS={decoded}");
    println!("cargo:rerun-if-changed=assets/collect-script.mjs");
    // 礼物目录与缩略图由 tools/prepare_gifts.py 生成，内嵌到可执行文件。
    println!("cargo:rerun-if-changed=assets/gifts/gifts.json");
    println!("cargo:rerun-if-changed=assets/gifts/gift-thumbs.jpg");
}
