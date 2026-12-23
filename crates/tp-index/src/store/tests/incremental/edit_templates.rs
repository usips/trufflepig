//! File bodies for random edits: few names, many variants, so definitions,
//! module paths, and configuration keys collide. Variant 0 of every file fits
//! the others: imports resolve and the class extension chain is complete.
use std::fmt::Write as _;
use std::path::Path;

pub(super) const NAMES: [&str; 4] = ["alpha", "beta", "gamma", "helper"];
/// More same-named definitions than a candidate list keeps.
const FLOOD_DEFINITIONS: usize = 70;

fn extension(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
}

pub(super) fn flood(path: &str, name: &str) -> String {
    let mut source = String::new();
    for index in 0..FLOOD_DEFINITIONS {
        let _ = match extension(path) {
            "rs" => writeln!(source, "mod m{index} {{ pub fn {name}() {{}} }}"),
            "ts" | "js" => writeln!(source, "class C{index} {{ {name}() {{}} }}"),
            _ => writeln!(source, "function {name}() end"),
        };
    }
    source
}

pub(super) fn template(path: &str, variant: u8) -> String {
    let index = usize::from(variant);
    let (one, two) = (NAMES[index % 4], NAMES[(index / 2 + 1) % 4]);
    match path {
        "src/XF.php" => xf_aliases(variant),
        "trufflepig.json" => format!(
            "{{\"rojo_project\":\"{}\"}}",
            ["default.project.json", "missing.json"][index % 2]
        ),
        "default.project.json" => format!(
            "{{\"tree\":{{\"Shared\":{{\"$path\":\"{}\"}}}}}}",
            ["lua", "lua/a", "gone"][index % 3]
        ),
        _ => match extension(path) {
            "rs" => format!(
                "pub fn {one}() {{ {two}(); }}\nmod tests {{ use super::*; fn check() {{ {one}(); }} }}\n"
            ),
            "ts" | "js" => web_module(variant, one, two),
            "luau" => format!(
                "local first = require('./{}')\nlocal second = require('@shared/a')\nlocal third = require(game.Shared.{})\nlocal function {one}() {two}() end\nreturn {one}\n",
                ["a", "b"][index % 2],
                ["a", "b"][index / 2 % 2],
            ),
            "dme" | "dm" => format!(
                "#include \"{}\"\n/proc/{one}()\n\t{two}()\n",
                ["a.dm", "dm\\a.dm", "world.dme"][index % 3]
            ),
            "cs" => format!("class {two} {{ void {one}() {{ {two}(); }} }}\n"),
            "php" => php_class(path, variant),
            "xml" => class_extensions(variant),
            "json" if path.ends_with("addon.json") => format!(
                "{{\"title\":\"{one}\",\"require\":{{\"{}\":[1,\"any\"]}}}}",
                ["Foo", "Bar", "XF"][index % 3]
            ),
            "json" => typescript_config(variant),
            "luaurc" | "" if path.ends_with(".luaurc") => format!(
                "{{\"aliases\":{{\"shared\":\"{}\"}}}}",
                [".", "lua", "a", ".."][index % 4]
            ),
            _ => format!("{one} {two} free text {variant}\n"),
        },
    }
}

fn web_module(variant: u8, one: &str, two: &str) -> String {
    let import = [
        "./a",
        "./a.ts",
        "@lib/a",
        "../a",
        "./b.js",
        "./lib/a",
        "a",
        "./a/index",
    ][usize::from(variant % 8)];
    let nested = if variant.is_multiple_of(3) {
        "module Nested { export const inner = 1; }\n"
    } else {
        ""
    };
    format!(
        "{nested}import {{ {one} }} from '{import}';\nexport function {two}() {{ {one}(); require('{import}'); }}\n"
    )
}

fn typescript_config(variant: u8) -> String {
    match variant % 4 {
        0 => r#"{"compilerOptions":{"paths":{"@lib/*":["web/*","./*"]}}}"#,
        1 => r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["lib/*"]}}}"#,
        2 => r#"{"extends":"./other.json"}"#,
        _ => "not json",
    }
    .into()
}

fn xf_aliases(variant: u8) -> String {
    let namespaces = ["'Widget'", ""][usize::from(variant % 2)];
    format!(
        "<?php\nclass XF\n{{\n    public static function getAliasableNamespaces(): array {{ return [{namespaces}]; }}\n    public static function getUnaliasableNamespaces(): array {{ return []; }}\n}}\n"
    )
}

fn php_class(path: &str, variant: u8) -> String {
    let method = ["run", "execute"][usize::from(variant / 4 % 2)];
    let call = format!("public function {method}() {{ return parent::run(); }}");
    let body = match variant % 4 {
        0 if path.ends_with("Base.php") => {
            format!("namespace XF\\Widget;\nclass Base {{ public function {method}() {{}} }}")
        }
        0 => format!("namespace Foo\\Widget;\nclass Base extends XFCP_Base {{ {call} }}"),
        // Without a call, only the relationship shows that the parent changed.
        1 if variant > 4 => {
            "namespace App;\nuse XF\\Widget\\Base;\nclass Child extends Base {}".into()
        }
        1 => {
            format!("namespace App;\nuse XF\\Widget\\Base;\nclass Child extends Base {{ {call} }}")
        }
        2 => format!("namespace App;\nclass Child extends Missing {{ {call} }}"),
        _ => format!(
            "namespace XF\\Widget;\nif (X) {{ class Base {{ use Shared; {call} }} }}\nclass Other extends Base {{ {call} }}"
        ),
    };
    format!("<?php\n{body}\n")
}

fn class_extensions(variant: u8) -> String {
    let (to, order) = [("Foo\\Widget\\Base", 10), ("App\\Child", 20)][usize::from(variant % 2)];
    let active = u8::from(variant % 3 != 1);
    let malformed = if variant == 7 { "<" } else { "" };
    format!(
        "<class_extensions><extension from_class=\"XF\\Widget\\Base\" to_class=\"{to}\" active=\"{active}\" execute_order=\"{order}\"/>{malformed}</class_extensions>"
    )
}
