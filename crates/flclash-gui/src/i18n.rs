//! Tiny bilingual (Chinese / English) string helper.
//!
//! Owner: ui-design (D). Chinese is the default locale; English must be
//! complete. Pages call `tr(ctx.lang, "中文", "English")`.

use flclash_core::model::Lang;

pub fn tr(lang: Lang, zh: &'static str, en: &'static str) -> &'static str {
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}

pub fn is_zh(lang: Lang) -> bool {
    matches!(lang, Lang::Zh)
}
