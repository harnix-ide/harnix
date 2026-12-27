//! 图形取自 ui-prototype-v3.html 的 ICONS，按原稿使用 1.5 像素描边。
use rune::Icon;

macro_rules! glyph {
    ($id:ident, $body:literal) => {
        pub(super) static $id: Icon = Icon {
            name: stringify!($id),
            view: 16.0,
            body: concat!(r#"<g fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">"#, $body, "</g>"),
        };
    };
}

pub(super) static LOGO: Icon = Icon {
    name: "Harnix",
    view: 100.0,
    body: r#"<path fill="currentColor" d="M0 0H24V43L76 33V0H100V100H76V57L24 67V100H0Z"/>"#,
};
glyph!(
    PANEL,
    r#"<rect x="2" y="2.5" width="12" height="11" rx="1.5"/><line x1="6" y1="2.5" x2="6" y2="13.5"/>"#
);
glyph!(
    PANEL_RIGHT,
    r#"<rect x="2" y="2.5" width="12" height="11" rx="1.5"/><line x1="10" y1="2.5" x2="10" y2="13.5"/>"#
);
glyph!(
    HOME,
    r#"<path d="M2.5 7.5 8 2.5l5.5 5v5.5a1 1 0 0 1-1 1h-9a1 1 0 0 1-1-1z"/>"#
);
glyph!(
    SEARCH,
    r#"<circle cx="7" cy="7" r="4.5"/><line x1="10.5" y1="10.5" x2="14" y2="14"/>"#
);
glyph!(
    PLUS,
    r#"<line x1="8" y1="3" x2="8" y2="13"/><line x1="3" y1="8" x2="13" y2="8"/>"#
);
glyph!(
    SPLIT_PANE,
    r#"<rect x="1.5" y="2" width="13" height="12" rx="2"/><path d="M8 2v12"/>"#
);
glyph!(
    EXPAND_PANE,
    r#"<path d="M2 6V2h4m4 0h4v4m0 4v4h-4m-4 0H2v-4"/>"#
);
glyph!(
    RESTORE_PANE,
    r#"<path d="M6 2v4H2m12 0h-4V2m0 12v-4h4M2 10h4v4"/>"#
);
glyph!(
    SETTINGS,
    r#"<path d="M6.7 1.4h2.6l.5 1.7 1.5.9 1.7-.4 1.3 2.2L13 7.2v1.6l1.3 1.4-1.3 2.2-1.7-.4-1.5.9-.5 1.7H6.7l-.5-1.7-1.5-.9-1.7.4-1.3-2.2L3 8.8V7.2L1.7 5.8 3 3.6l1.7.4 1.5-.9z"/><circle cx="8" cy="8" r="2.2"/>"#
);
glyph!(
    FOLDER,
    r#"<path d="M2 4.5a1 1 0 0 1 1-1h3.2l1.3 1.5H13a1 1 0 0 1 1 1v6.5a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1z"/>"#
);
glyph!(
    FOLDER_OPEN,
    r#"<path d="M2 4.5a1 1 0 0 1 1-1h3.2l1.3 1.5H12a1 1 0 0 1 1 1V7"/><path d="M2 7h12.2a.8.8 0 0 1 .78.98l-1.1 4.6a1 1 0 0 1-.98.77H3.1a1 1 0 0 1-.98-.78L1.1 7.8A.8.8 0 0 1 2 7z"/>"#
);
glyph!(
    FILE,
    r#"<path d="M4 2h5.5L13 5.5V13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1z"/><path d="M9.5 2v3.5H13"/>"#
);
glyph!(
    FILE_CODE,
    r#"<path d="M4 2h5.5L13 5.5V13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1z"/><path d="M9.5 2v3.5H13M6 8.5 4.8 9.8 6 11.1M10 8.5l1.2 1.3L10 11.1"/>"#
);
glyph!(
    FILE_TEXT,
    r#"<path d="M4 2h5.5L13 5.5V13a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1z"/><path d="M9.5 2v3.5H13M5.5 8h5M5.5 10.5h5M5.5 13h3"/>"#
);
glyph!(
    DIFF,
    r#"<line x1="5" y1="3.5" x2="5" y2="8.5"/><line x1="2.5" y1="6" x2="7.5" y2="6"/><line x1="8.5" y1="11.5" x2="13.5" y2="11.5"/><line x1="2.5" y1="12" x2="3" y2="12"/>"#
);
glyph!(
    TERMINAL,
    r#"<rect x="2" y="3" width="12" height="10" rx="1.5"/><path d="M4.8 6.5 7 8.3 4.8 10M8.5 10.2h2.7"/>"#
);
glyph!(
    TRANSFER,
    r#"<path d="M5 3v10M5 3 2.8 5.2M5 3l2.2 2.2M11 13V3M11 13l-2.2-2.2M11 13l2.2-2.2"/>"#
);
glyph!(
    SHIELD,
    r#"<path d="M8 2 3 4v3.8c0 3.1 2.1 5.4 5 6.2 2.9-.8 5-3.1 5-6.2V4z"/>"#
);
glyph!(
    SHIELD_CHECK,
    r#"<path d="M8 2 3 4v3.8c0 3.1 2.1 5.4 5 6.2 2.9-.8 5-3.1 5-6.2V4z"/><path d="m5.8 8 1.6 1.6 2.8-3"/>"#
);
glyph!(
    SHIELD_ALERT,
    r#"<path d="M8 2 3 4v3.8c0 3.1 2.1 5.4 5 6.2 2.9-.8 5-3.1 5-6.2V4z"/><line x1="8" y1="5.6" x2="8" y2="8.8"/><circle cx="8" cy="10.9" r=".6" fill="currentColor" stroke="none"/>"#
);
glyph!(
    LOCK,
    r#"<rect x="3.5" y="7" width="9" height="6.5" rx="1.5"/><path d="M5.5 7V5.2a2.5 2.5 0 0 1 5 0V7"/>"#
);
glyph!(
    ROLE_DESIGN,
    r#"<path d="M2.5 13.5 3.4 9.9 10.7 2.6a1.4 1.4 0 0 1 2 2L5.4 11.9z"/><path d="M9.5 3.8 12.2 6.5"/>"#
);
glyph!(
    ROLE_CODE,
    r#"<path d="M5.2 4.2 2 8l3.2 3.8M10.8 4.2 14 8l-3.2 3.8M9.2 3.2 6.8 12.8"/>"#
);
glyph!(
    ROLE_DIAGNOSE,
    r#"<path d="M1.8 8.2h2.5l1.4-4 2.6 7.6 1.7-4.6 1 1h3.2"/>"#
);
glyph!(
    ROLE_FIX,
    r#"<path d="M4 12.5 11.5 5M9.5 3.5l3 3M6.5 6.5l3 3"/>"#
);
glyph!(
    ROLE_REVIEW,
    r#"<path d="M1.8 8s2.4-4.2 6.2-4.2S14.2 8 14.2 8s-2.4 4.2-6.2 4.2S1.8 8 1.8 8z"/><circle cx="8" cy="8" r="2"/>"#
);
glyph!(
    CUBE,
    r#"<path d="m8 2 5 2.8v6.4L8 14l-5-2.8V4.8z"/><path d="M3 4.8 8 7.6l5-2.8M8 7.6V14"/>"#
);
glyph!(
    GLOBE,
    r#"<circle cx="8" cy="8" r="6"/><path d="M2 8h12M8 2c2 1.8 3 3.8 3 6s-1 4.2-3 6c-2-1.8-3-3.8-3-6s1-4.2 3-6z"/>"#
);
glyph!(
    AT,
    r#"<circle cx="8" cy="8" r="2.6"/><path d="M10.6 8v1.2a1.7 1.7 0 0 0 3.4 0V8a6 6 0 1 0-2.3 4.6"/>"#
);
glyph!(SLASH, r#"<path d="M10.5 2.8 5.5 13.2"/>"#);
glyph!(
    SEND,
    r#"<line x1="8" y1="13" x2="8" y2="3.5"/><path d="M4.2 7.2 8 3.2l3.8 4"/>"#
);
glyph!(
    STOP,
    r#"<rect x="4.5" y="4.5" width="7" height="7" rx="1" fill="currentColor" stroke="none"/>"#
);
glyph!(
    WIDTH,
    r#"<path d="M5 5 2 8l3 3M11 5l3 3-3 3"/><line x1="2.5" y1="8" x2="13.5" y2="8"/>"#
);
glyph!(
    CLOSE,
    r#"<line x1="4" y1="4" x2="12" y2="12"/><line x1="12" y1="4" x2="4" y2="12"/>"#
);
glyph!(CHECK, r#"<path d="m3 8.5 3.2 3.2L13 4.8"/>"#);
glyph!(
    CIRCLE_CHECK,
    r#"<circle cx="8" cy="8" r="5.7"/><path d="m5.4 8.2 1.7 1.7 3.5-3.8"/>"#
);
glyph!(
    ALERT,
    r#"<path d="M8 2.2 14.2 13H1.8z"/><line x1="8" y1="6.2" x2="8" y2="9.4"/><circle cx="8" cy="11.3" r=".6" fill="currentColor" stroke="none"/>"#
);
glyph!(
    INFO,
    r#"<circle cx="8" cy="8" r="5.8"/><line x1="8" y1="7.3" x2="8" y2="11"/><circle cx="8" cy="5.1" r=".6" fill="currentColor" stroke="none"/>"#
);
glyph!(
    COPY,
    r#"<rect x="5.5" y="5.5" width="8" height="8" rx="1.5"/><path d="M3.5 10.5H3a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1h6.5a1 1 0 0 1 1 1v.5"/>"#
);
glyph!(
    BRANCH,
    r#"<circle cx="4" cy="3.5" r="1.5"/><circle cx="4" cy="12.5" r="1.5"/><circle cx="12" cy="5.5" r="1.5"/><path d="M4 5v6M12 7v1.5a2.5 2.5 0 0 1-2.5 2.5H4"/>"#
);
glyph!(CHEVRON_RIGHT, r#"<path d="m6 3.8 4.4 4.2L6 12.2"/>"#);
glyph!(CHEVRON_DOWN, r#"<path d="m3.8 6 4.2 4.4L12.2 6"/>"#);
glyph!(CHEVRON_UP, r#"<path d="m3.8 10 4.2-4.4L12.2 10"/>"#);
glyph!(
    EXTERNAL,
    r#"<path d="M9 2.5h4.5V7M13.5 2.5 7.8 8.2"/><path d="M12 9v3.5a1 1 0 0 1-1 1H3.5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1H7"/>"#
);
glyph!(UPLOAD, r#"<path d="M8 11.5V3.5M5 6.4l3-3 3 3M3 13h10"/>"#);
glyph!(DOWNLOAD, r#"<path d="M8 3v8M5 8.2l3 3 3-3M3 13h10"/>"#);
glyph!(
    TRASH,
    r#"<path d="M3.5 4.5h9M6 4.5V3h4v1.5M4.5 4.5l.6 8a1 1 0 0 0 1 .9h3.8a1 1 0 0 0 1-.9l.6-8"/>"#
);
glyph!(
    ZAP,
    r#"<path d="M8.6 1.8 3.8 8.7h3.4l-.8 5.5 4.8-6.9H7.8z"/>"#
);
glyph!(
    SERVER,
    r#"<rect x="2.5" y="3" width="11" height="4" rx="1"/><rect x="2.5" y="9" width="11" height="4" rx="1"/><line x1="4.5" y1="5" x2="4.6" y2="5"/><line x1="4.5" y1="11" x2="4.6" y2="11"/>"#
);
glyph!(
    DOTS,
    r#"<circle cx="3.5" cy="8" r=".8" fill="currentColor" stroke="none"/><circle cx="8" cy="8" r=".8" fill="currentColor" stroke="none"/><circle cx="12.5" cy="8" r=".8" fill="currentColor" stroke="none"/>"#
);
glyph!(MESSAGE, r#"<path d="M2.5 3.5h11v7.2h-6l-3 2.3v-2.3h-2z"/>"#);
glyph!(
    KEY,
    r#"<circle cx="5.5" cy="8" r="2.5"/><path d="M8 8h5.5M11 8v2M13 8v1.5"/>"#
);
glyph!(
    SUN,
    r#"<circle cx="8" cy="8" r="2.6"/><path d="M8 1.8v1.3M8 12.9v1.3M1.8 8h1.3M12.9 8h1.3M3.6 3.6l.9.9M11.5 11.5l.9.9M12.4 3.6l-.9.9M4.5 11.5l-.9.9"/>"#
);
glyph!(ARROW_RIGHT, r#"<path d="M3 8h10M9.5 4.5 13 8l-3.5 3.5"/>"#);
glyph!(
    REFRESH,
    r#"<path d="M13 8a5 5 0 1 1-1.4-3.5M13 2.8v2.7h-2.7"/>"#
);

glyph!(
    PAUSE,
    r#"<line x1="6" y1="4" x2="6" y2="12"/><line x1="10" y1="4" x2="10" y2="12"/>"#
);

glyph!(PLAY, r#"<path d="M5.5 3.6 12 8l-6.5 4.4z"/>"#);
glyph!(
    REWIND,
    r#"<path d="M3.5 6.5A5.3 5.3 0 1 1 3 9.4"/><path d="M3.2 3.2v3.5h3.5"/>"#
);
glyph!(
    IMAGE,
    r#"<rect x="2" y="3" width="12" height="10" rx="1.5"/><circle cx="5.5" cy="6.2" r="1"/><path d="M2.5 11.2 6 8l2.5 2.4 1.8-1.6 3.2 2.8"/>"#
);
