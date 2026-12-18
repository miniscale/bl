//! 应用版本来自 Cargo，更新日志直接嵌入仓库中的同一份 Markdown，离线可读。
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CHANGELOG: &str = include_str!("../CHANGELOG.md");

#[derive(Debug, PartialEq, Eq)]
pub enum ChangeLine<'a> {
    Release(&'a str),
    Group(&'a str),
    Item(&'a str),
    Text(&'a str),
}

/// 日志采用版本标题、分组标题与列表。其他正文原样展示，避免新增说明时静默丢失。
pub fn change_lines() -> impl Iterator<Item = ChangeLine<'static>> {
    CHANGELOG.lines().filter_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with("# ") {
            None
        } else if let Some(title) = line.strip_prefix("## ") {
            Some(ChangeLine::Release(title))
        } else if let Some(title) = line.strip_prefix("### ") {
            Some(ChangeLine::Group(title))
        } else if let Some(item) = line.strip_prefix("- ") {
            Some(ChangeLine::Item(item))
        } else {
            Some(ChangeLine::Text(line))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_log_starts_with_the_cargo_version() {
        assert_eq!(change_lines().next(), Some(ChangeLine::Release(VERSION)));
    }

    #[test]
    fn every_bundled_item_has_a_release_and_group() {
        let mut release = false;
        let mut group = false;
        let mut items = 0;
        for line in change_lines() {
            match line {
                ChangeLine::Release(title) => {
                    assert!(!title.is_empty());
                    release = true;
                    group = false;
                }
                ChangeLine::Group(title) => {
                    assert!(release && !title.is_empty());
                    group = true;
                }
                ChangeLine::Item(body) => {
                    assert!(release && group && !body.is_empty());
                    items += 1;
                }
                ChangeLine::Text(_) => {}
            }
        }
        assert!(items > 0);
    }
}
