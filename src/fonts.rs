use std::sync::{Arc, OnceLock};

use usvg::fontdb::{Database, Family, Query, Source};
use usvg::FontdbResolver;

const FALLBACK: &str = "Hack";

fn font_database(system_fonts: bool) -> Database {
    let mut db = Database::new();
    if system_fonts {
        db.load_system_fonts();
    }
    db.load_font_source(Source::Binary(Arc::new(&include_bytes!("../assets/Hack-Regular.ttf")[..])));
    if db.query(&Query { families: &[Family::Serif], ..Default::default() }).is_none() {
        db.set_serif_family(FALLBACK);
    }
    if db.query(&Query { families: &[Family::SansSerif], ..Default::default() }).is_none() {
        db.set_sans_serif_family(FALLBACK);
    }
    db
}

pub(crate) fn svg_resolver() -> FontdbResolver {
    static DB: OnceLock<Arc<Database>> = OnceLock::new();
    FontdbResolver::new(|| DB.get_or_init(|| Arc::new(font_database(!cfg!(target_family = "wasm")))).clone())
}

pub(crate) fn preview_resolver() -> FontdbResolver {
    static DB: OnceLock<Arc<Database>> = OnceLock::new();
    FontdbResolver::new(|| DB.get_or_init(|| Arc::new(font_database(false))).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_hack_is_loaded_after_system_fonts() {
        let db = font_database(true);
        let last = db.faces().last().expect("missing bundled font");
        assert!(
            matches!(last.source, Source::Binary(_)),
            "expected bundled Hack after system fonts; last face is {}",
            last.post_script_name,
        );
    }

    #[test]
    fn svg_text_is_outlined_without_system_fonts() {
        let db = font_database(false);
        assert_eq!(db.faces().count(), 1);
        let fonts = FontdbResolver::new(|| db);
        let resolvers = usvg::Resolvers { font: &fonts, ..Default::default() };
        for family in ["sans-serif", "Hack", "Missing Example Font"] {
            let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="50">
                <text x="5" y="30" font-family="{family}" font-weight="bold">50 mm/s — 25%</text>
                <text x="5" y="45" font-family="{family}">—</text>
                </svg>"#);
            let tree = usvg::Tree::from_str(&svg, &Default::default(), &resolvers).unwrap();
            let [usvg::Node::Text(text), usvg::Node::Text(dash)] = tree.root().children() else { panic!("missing text for {family}") };
            assert!(!text.flattened().children().is_empty(), "missing outlines for {family}");
            assert!(!dash.flattened().children().is_empty(), "missing em dash outline for {family}");
        }
    }
}
