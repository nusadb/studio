//! Moving preferences between [`Settings`] and the window: the Settings screen, the theme,
//! and the values the rest of the code reads through [`crate::prefs`].

use slint::ComponentHandle;

use crate::prefs;
use crate::settings::Settings;
use crate::ui::{self, AppWindow};

/// Put `chosen` on screen and into effect.
pub fn show(window: &AppWindow, chosen: &Settings) {
    let p = window.global::<ui::Prefs>();
    p.set_theme(chosen.theme.as_str().into());
    p.set_density(chosen.density.as_str().into());
    p.set_line_numbers(chosen.line_numbers);
    p.set_word_wrap(chosen.word_wrap);
    p.set_suggest(chosen.suggest);
    p.set_keyword_upper(chosen.keyword_upper);
    p.set_stop_on_error(chosen.stop_on_error);
    p.set_confirm_dev(chosen.confirm_dev);
    p.set_null_text(chosen.null_text.as_str().into());
    p.set_striped(chosen.striped);
    p.set_csv_separator(chosen.csv_separator.as_str().into());
    p.set_csv_header(chosen.csv_header);
    p.set_show_system(chosen.show_system);
    p.set_column_types(chosen.column_types);
    p.set_count_rows(chosen.count_rows);
    p.set_auto_commit(chosen.auto_commit);
    p.set_statement_timeout(i32::try_from(chosen.statement_timeout).unwrap_or(0));
    p.set_connect_timeout(i32::try_from(chosen.connect_timeout).unwrap_or(8));
    p.set_reopen_last(chosen.reopen_last);
    p.set_restore_tabs(chosen.restore_tabs);
    p.set_confirm_exit(chosen.confirm_exit);
    let dark = match chosen.theme.as_str() {
        "system" => window.get_system_dark(),
        "dark" => true,
        _ => false,
    };
    window.global::<ui::Theme>().set_dark(dark);
    #[allow(clippy::cast_precision_loss)]
    window
        .global::<ui::Metrics>()
        .set_text_code(chosen.editor_font as f32);
    window.set_setting_page_size(i32::try_from(chosen.page_size).unwrap_or(200));
    window.set_setting_details(chosen.details_panel);
    window.set_inspector_visible(chosen.details_panel);
    window.set_setting_result_rows(i32::try_from(chosen.result_rows).unwrap_or(0));
    window.set_setting_history(i32::try_from(chosen.history).unwrap_or(100));
    window.set_editor_share(chosen.editor_share);
    prefs::apply(chosen);
}

/// What the window shows, as settings to save (the last database is the caller's).
#[must_use]
pub fn read(w: &AppWindow) -> Settings {
    let p = w.global::<ui::Prefs>();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let current = Settings {
        dark: w.global::<ui::Theme>().get_dark(),
        editor_font: w.global::<ui::Metrics>().get_text_code().round() as u32,
        page_size: usize::try_from(w.get_setting_page_size()).unwrap_or(200),
        details_panel: w.get_setting_details(),
        result_rows: usize::try_from(w.get_setting_result_rows()).unwrap_or(0),
        history: usize::try_from(w.get_setting_history()).unwrap_or(100),
        editor_share: w.get_editor_share(),
        theme: p.get_theme().to_string(),
        density: p.get_density().to_string(),
        line_numbers: p.get_line_numbers(),
        word_wrap: p.get_word_wrap(),
        suggest: p.get_suggest(),
        keyword_upper: p.get_keyword_upper(),
        stop_on_error: p.get_stop_on_error(),
        confirm_dev: p.get_confirm_dev(),
        null_text: p.get_null_text().to_string(),
        striped: p.get_striped(),
        csv_separator: p.get_csv_separator().to_string(),
        csv_header: p.get_csv_header(),
        show_system: p.get_show_system(),
        column_types: p.get_column_types(),
        count_rows: p.get_count_rows(),
        auto_commit: p.get_auto_commit(),
        statement_timeout: u32::try_from(p.get_statement_timeout()).unwrap_or(0),
        connect_timeout: u32::try_from(p.get_connect_timeout()).unwrap_or(8),
        reopen_last: p.get_reopen_last(),
        restore_tabs: p.get_restore_tabs(),
        confirm_exit: p.get_confirm_exit(),
        last_server: None,
        last_database: String::new(),
    }
    .sane();
    prefs::apply(&current);
    current
}

/// Whether a setting whose name and note are `text` matches the search `query`: every word
/// of the query appears in it, in any case. An empty query matches everything.
#[must_use]
pub fn hit(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query
        .split_whitespace()
        .all(|word| text.contains(&word.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::hit;

    #[test]
    fn search_matches_every_word_in_any_case() {
        assert!(hit("Statement timeout The server cancels", ""));
        assert!(hit("Statement timeout The server cancels", "TIME server"));
        assert!(!hit("Statement timeout", "timeout csv"));
    }
}
