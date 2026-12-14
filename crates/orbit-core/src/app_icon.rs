//! Static table of selectable app icons (zero AppKit / `objc2` dependency).

/// One icon to choose: its id in `settings.json`, the name Settings shows,
/// and the drawing.
pub struct AppIcon {
    pub id: &'static str,
    pub name: &'static str,
    pub svg: &'static str,
}

macro_rules! icons {
    ($(($id:literal, $name:literal)),* $(,)?) => {
        &[$(AppIcon {
            id: $id,
            name: $name,
            svg: include_str!(concat!("../../../app/assets/app-icons/", $id, ".svg")),
        }),*]
    };
}

/// Every icon, the bundle's own first.
pub const ICONS: &[AppIcon] = icons![
    ("sedna", "Sedna"),
    ("sedna-obsidian", "Sedna Obsidian"),
    ("sedna-graphite", "Sedna Graphite"),
    ("sedna-ice", "Sedna Ice"),
    ("sedna-midnight", "Sedna Midnight"),
    ("sedna-pearl", "Sedna Pearl"),
    ("mono", "Mono"),
    ("pixel-color", "Pixel Color"),
    ("cyber", "Cyber"),
    ("ocean", "Ocean"),
    ("ember", "Ember"),
    ("vapor", "Vapor"),
    ("mono-light", "Mono Light"),
    ("candy", "Candy"),
    ("amber", "Amber"),
    ("ice", "Ice"),
    ("dawn", "Dawn"),
];

/// The icon the app bundle has.
pub const DEFAULT: &str = ICONS[0].id;

pub fn find(id: &str) -> Option<&'static AppIcon> {
    ICONS.iter().find(|icon| icon.id == id)
}

/// The file an icon is served as to the browser's own pages.
pub fn page_file(id: &str) -> String {
    format!("app-icon-{id}.svg")
}
