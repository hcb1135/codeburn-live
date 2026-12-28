use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// 构建期将 app/renderer/assets/providers 下的所有 SVG 栅格化为 64x64 高清透明 PNG，
/// 并将 PNG/JPG 直接复制到 OUT_DIR/providers，同时生成 embedded_icons.rs 嵌入二进制，
/// 实现零运行时 SVG 解析开销与零外部资源依赖。
fn bake_provider_icons(out_dir: &Path) {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let src_dir = manifest_dir.join("..").join("app").join("renderer").join("assets").join("providers");
    let dst_dir = out_dir.join("providers");
    fs::create_dir_all(&dst_dir).expect("create OUT_DIR/providers");

    println!("cargo:rerun-if-changed={}", src_dir.display());

    // provider_id -> asset filename (mirrors app/renderer/widget/WidgetApp.tsx PROVIDER_ICONS)
    let mappings: &[(&str, &str)] = &[
        ("antigravity", "antigravity.png"),
        ("claude", "claude.svg"),
        ("cline", "cline.svg"),
        ("cline-cli", "cline.svg"),
        ("codewhale", "codewhale.svg"),
        ("codex", "openai-dark.svg"),
        ("copilot", "copilot-dark.svg"),
        ("crush", "crush.png"),
        ("cursor", "cursor-dark.svg"),
        ("cursor-agent", "cursor-dark.svg"),
        ("devin", "devin.png"),
        ("droid", "droid.png"),
        ("dsh", "dsh.png"),
        ("forge", "forge.png"),
        ("gemini", "gemini.svg"),
        ("goose", "goose.png"),
        ("grok", "grok-dark.svg"),
        ("grokbot", "grok-dark.svg"),
        ("hermes", "hermes.png"),
        ("ibm-bob", "ibm-bob.svg"),
        ("kilo-code", "kilo-code.png"),
        ("kimi", "kimi.svg"),
        ("kimicode", "kimi.svg"),
        ("kiro", "kiro.png"),
        ("mistral-vibe", "mistral-vibe.svg"),
        ("mux", "mux.png"),
        ("openclaw", "openclaw.jpg"),
        ("opencode", "opencode-dark.svg"),
        ("pi", "pi.png"),
        ("qwen", "qwen-dark.svg"),
        ("vercel-gateway", "vercel-gateway.png"),
        ("warp", "warp.jpg"),
        ("zcode", "zcode.jpg"),
        ("zed", "zed.jpg"),
        ("zerostack", "zerostack.png"),
    ];

    let mut unique_files = std::collections::BTreeMap::<String, String>::new();
    for (_, file) in mappings {
        if unique_files.contains_key(*file) {
            continue;
        }
        let src_path = src_dir.join(file);
        if !src_path.exists() {
            continue;
        }
        let out_name = if file.ends_with(".svg") {
            let stem = file.trim_end_matches(".svg");
            let png_name = format!("{stem}.png");
            let dst_path = dst_dir.join(&png_name);
            if let Ok(svg_data) = fs::read(&src_path) {
                let opt = resvg::usvg::Options::default();
                if let Ok(tree) = resvg::usvg::Tree::from_data(&svg_data, &opt) {
                    let size = 64u32;
                    if let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(size, size) {
                        let tree_size = tree.size();
                        let scale = (size as f32 / tree_size.width().max(1.0))
                            .min(size as f32 / tree_size.height().max(1.0));
                        let dx = (size as f32 - tree_size.width() * scale) * 0.5;
                        let dy = (size as f32 - tree_size.height() * scale) * 0.5;
                        let tf = resvg::tiny_skia::Transform::from_scale(scale, scale)
                            .post_translate(dx, dy);
                        resvg::render(&tree, tf, &mut pixmap.as_mut());
                        let _ = pixmap.save_png(&dst_path);
                    }
                }
            }
            png_name
        } else {
            let dst_path = dst_dir.join(file);
            let _ = fs::copy(&src_path, &dst_path);
            (*file).to_string()
        };
        if dst_dir.join(&out_name).exists() {
            unique_files.insert((*file).to_string(), out_name);
        }
    }

    let mut code = String::from("pub fn embedded_provider_icon(provider: &str) -> Option<&'static [u8]> {\n    match provider {\n");
    for (prov, orig_file) in mappings {
        if let Some(out_name) = unique_files.get(*orig_file) {
            let full = dst_dir.join(out_name);
            let escaped = full.to_string_lossy().replace('\\', "\\\\");
            code.push_str(&format!(
                "        \"{prov}\" => Some(include_bytes!(\"{escaped}\")),\n"
            ));
        }
    }
    code.push_str("        _ => None,\n    }\n}\n");
    fs::write(out_dir.join("embedded_icons.rs"), code).expect("write embedded_icons.rs");
}

fn main() {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    bake_provider_icons(&out_dir);

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let icon_path = manifest_dir.join("..").join("app").join("build").join("widget-icon.ico");
    println!("cargo:rerun-if-changed={}", icon_path.display());
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        if icon_path.exists() {
            // set_icon 默认以资源 ID 1 写入 GROUP_ICON，供 exe 图标与托盘 LoadImageW 共同加载
            res.set_icon(icon_path.to_str().unwrap());
        }
        res.set_manifest_file("app.manifest");
        res.set("ProductName", "CodeBurn Live");
        res.set("FileDescription", "CodeBurn Live Native Real-Time Monitor");
        res.set("CompanyName", "CodeBurn Live Community (hcb1135)");
        res.set("LegalCopyright", "Based on CodeBurn (c) 2026 AgentSeal (MIT); Modified by hcb1135");
        res.compile().expect("compile Windows resource");
    }
}
