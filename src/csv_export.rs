// 双引号负责保留分隔符和换行。对可能被表格软件解释成公式的内容，另加单引号前缀。
// 检查时跳过前导空白、控制字符和 BOM，并覆盖全角运算符；输出仍保留原文本的这些字符。
pub(crate) fn csv_cell(value: &str) -> String {
    let first =
        value.trim_start_matches(|c: char| c.is_whitespace() || c.is_control() || c == '\u{feff}');
    let dangerous = first.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
        || value.starts_with(['\t', '\r', '\n']);
    let prefix = if dangerous { "'" } else { "" };
    format!("\"{prefix}{}\"", value.replace('"', "\"\""))
}

#[test]
fn csv_cell_preserves_bytes_and_neutralizes_formula_prefixes() {
    for (input, expected) in [
        ("", "\"\""),
        ("  文,\"本\"\r\n", "\"  文,\"\"本\"\"\r\n\""),
        ("\t文本", "\"'\t文本\""),
        (" \u{feff}\u{1}=1", "\"' \u{feff}\u{1}=1\""),
        ("　＠名字", "\"'　＠名字\""),
    ] {
        assert_eq!(csv_cell(input).as_bytes(), expected.as_bytes());
    }
}
