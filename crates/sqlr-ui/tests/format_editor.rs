use sqlr_core::{FormatOptions, SqlSyntax};
use sqlr_ui::{Caret, EditorState, Pos};
#[test]
fn format_action_is_one_undo_group() {
    let mut editor = EditorState::new("select a,b from t", SqlSyntax::ansi());
    editor.format_sql(&FormatOptions::default());
    assert_eq!(editor.text(), "SELECT a, b\nFROM t");
    editor.apply_edit(sqlr_ui::EditCommand::Undo);
    assert_eq!(editor.text(), "select a,b from t");
    // Only the selected range is formatted.
    editor.set_carets(vec![Caret {
        anchor: Pos { line: 0, col: 0 },
        head: Pos { line: 0, col: 6 },
    }]);
    editor.format_sql(&FormatOptions::default());
    assert_eq!(editor.text(), "SELECT a,b from t");
}

#[test]
fn formatting_keeps_the_caret_and_the_selection_in_place() {
    let mut editor = EditorState::new(
        "select a,b from t where c=1;\nselect 2,3",
        SqlSyntax::ansi(),
    );
    editor.set_carets(vec![Caret::at(Pos { line: 0, col: 10 })]);
    editor.format_sql(&FormatOptions::default());
    assert_eq!(
        editor.text(),
        "SELECT a, b\nFROM t\nWHERE c = 1;\n\nSELECT 2, 3"
    );
    assert_eq!(
        editor.model().primary(),
        Caret::at(Pos { line: 0, col: 11 }),
        "still after the b"
    );
    let mut editor = EditorState::new("select 1,2; select 3", SqlSyntax::ansi());
    editor.set_carets(vec![Caret {
        anchor: Pos { line: 0, col: 0 },
        head: Pos { line: 0, col: 11 },
    }]);
    editor.format_sql(&FormatOptions::default());
    assert_eq!(editor.model().selected_text(), "SELECT 1, 2;");
}

#[test]
fn tab_and_newline_follow_indentation() {
    let mut editor = EditorState::new("(", SqlSyntax::ansi());
    editor.set_format_options(FormatOptions {
        indent: sqlr_core::Indent::Spaces(2),
        ..Default::default()
    });
    editor.set_carets(vec![Caret::at(Pos { line: 0, col: 1 })]);
    editor.apply_edit(sqlr_ui::EditCommand::Newline);
    assert_eq!(editor.text(), "(\n  ");
    editor.apply_edit(sqlr_ui::EditCommand::Tab);
    assert_eq!(editor.text(), "(\n    ");
}

#[test]
fn copy_line_down_is_undoable() {
    let mut editor = EditorState::new("select 1", SqlSyntax::ansi());
    editor.apply_edit(sqlr_ui::EditCommand::CopyLineDown);
    assert_eq!(editor.text(), "select 1\nselect 1");
    editor.apply_edit(sqlr_ui::EditCommand::Undo);
    assert_eq!(editor.text(), "select 1");
}
