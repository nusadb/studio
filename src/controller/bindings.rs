//! Wiring: every window and store callback bound to the controller, and the initial paint.

#[allow(clippy::wildcard_imports)]
use super::*;

/// Wire every window callback to `controller` and paint the initial state.
pub fn install(window: &AppWindow, controller: Rc<Controller>) {
    ACTIVE.with(|active| {
        active.replace(Some((Rc::clone(&controller), window.as_weak())));
    });

    window.set_version(env!("CARGO_PKG_VERSION").into());
    guard_view::install_close_guard(window, &controller);
    window.set_tree_rows(ModelRc::from(
        Rc::clone(&controller.tree_model) as Rc<dyn Model<Data = TreeRow>>
    ));
    let starter = controller.sql.borrow().clone();
    controller.replace_sql(window, &starter);
    window.set_result_summary(SharedString::new());
    controller.reset_form(window);
    controller.publish_data(window);
    controller.publish_history(window);
    controller.publish_tabs(window);
    controller.security_models.bind(window);
    controller.vault_load(window);
    controller.open_from_args(window);
    window.set_erd_boxes(ModelRc::from(
        Rc::clone(&controller.erd_boxes) as Rc<dyn Model<Data = crate::ui::ErdBox>>
    ));
    window.set_design_indexes(ModelRc::from(
        Rc::clone(&controller.design_index_model) as Rc<dyn Model<Data = DesignIndex>>
    ));
    window.set_design_fks(ModelRc::from(
        Rc::clone(&controller.design_fk_model) as Rc<dyn Model<Data = crate::ui::DesignFk>>
    ));
    window.set_design_columns(ModelRc::from(
        Rc::clone(&controller.design_model) as Rc<dyn Model<Data = DesignColumn>>
    ));

    // Every callback has the same shape: upgrade the window, then hand both to a method.
    macro_rules! bind {
        ($setter:ident, | $c:ident, $w:ident $(, $arg:ident)* | $body:expr) => {{
            let weak = window.as_weak();
            let handler = Rc::clone(&controller);
            window.$setter(move |$($arg),*| {
                let Some($w) = weak.upgrade() else {
                    return;
                };
                let $c = &handler;
                $body;
            });
        }};
    }

    // Profile and Vectors tabs talk through globals rather than window properties.
    macro_rules! bind_global {
        ($global:ty, $setter:ident, | $c:ident, $w:ident $(, $arg:ident)* | $body:expr) => {{
            let weak = window.as_weak();
            let handler = Rc::clone(&controller);
            window.global::<$global>().$setter(move |$($arg),*| {
                let Some($w) = weak.upgrade() else {
                    return;
                };
                let $c = &handler;
                $body;
            });
        }};
    }
    bind_global!(
        crate::ui::SelectionStore,
        on_query_block,
        |c, w, r1, c1, r2, c2| {
            c.selection_summary(&w, false, (r1, c1, r2, c2));
        }
    );
    bind_global!(
        crate::ui::SelectionStore,
        on_data_block,
        |c, w, r1, c1, r2, c2| {
            c.selection_summary(&w, true, (r1, c1, r2, c2));
        }
    );
    bind_global!(crate::ui::ChartStore, on_opened, |c, w| c.chart_opened(&w));
    bind_global!(crate::ui::ChartStore, on_set, |c, w, what, number, text| {
        c.chart_set(&w, &what, number, &text);
    });
    bind_global!(crate::ui::ChartStore, on_copy_data, |c, w| c
        .chart_copy_data(&w));
    bind_global!(crate::ui::ChartStore, on_export_svg, |c, w| c
        .chart_export(&w));
    bind_global!(crate::ui::ChartStore, on_copy_svg, |c, w| c.chart_copy(&w));
    bind_global!(crate::ui::ChartStore, on_resized, |c, w, width, height| c
        .chart_resized(&w, width, height));
    {
        let weak = window.as_weak();
        window
            .global::<crate::ui::ChartStore>()
            .on_hit(move |x, y| {
                weak.upgrade()
                    .map(|w| Controller::chart_hit(&w, x, y))
                    .unwrap_or_default()
            });
    }
    bind_global!(crate::ui::ChartStore, on_zoom, |_c, w, at, factor| {
        Controller::chart_zoom(&w, at, factor);
    });
    bind_global!(crate::ui::ChartStore, on_pan, |_c, w, delta| {
        Controller::chart_pan(&w, delta);
    });
    bind_global!(crate::ui::ChartStore, on_view_at, |_c, w, from| {
        Controller::chart_view_at(&w, from);
    });
    bind_global!(crate::ui::ChartStore, on_reset_view, |_c, w| {
        Controller::chart_reset_view(&w);
    });
    bind_global!(crate::ui::PivotStore, on_opened, |c, w| c.pivot_opened(&w));
    bind_global!(crate::ui::PivotStore, on_set, |c, w, what, number, text| {
        c.pivot_set(&w, &what, number, &text);
    });
    bind_global!(
        crate::ui::PivotStore,
        on_copy_cells,
        |c, w, r1, c1, r2, c2, h| {
            c.pivot_copy(&w, r1, c1, r2, c2, h);
        }
    );
    bind_global!(crate::ui::PivotStore, on_open_sql, |c, w| c
        .pivot_open_sql(&w));
    bind_global!(crate::ui::ProfileStore, on_run, |c, w, sample| c
        .profile_run(&w, sample));
    bind_global!(crate::ui::ProfileStore, on_open_sql, |c, w| c
        .profile_open_sql(&w));
    bind_global!(crate::ui::ProfileStore, on_copy_markdown, |c, w| c
        .profile_copy_markdown(&w));
    bind_global!(crate::ui::ProfileStore, on_export_csv, |c, w| c
        .profile_export_csv(&w));
    bind_global!(crate::ui::VectorStore, on_pick_column, |c, w, i| {
        w.global::<crate::ui::VectorStore>().set_column(i);
        w.global::<crate::ui::VectorStore>()
            .set_plan(SharedString::new());
        c.vectors_publish(&w);
    });
    bind_global!(crate::ui::VectorStore, on_pick_metric, |c, w, i| {
        let _ = c;
        w.global::<crate::ui::VectorStore>().set_metric(i);
    });
    bind_global!(crate::ui::VectorStore, on_pick_text_column, |c, w, i| {
        let _ = c;
        w.global::<crate::ui::VectorStore>().set_text_column(i);
    });
    bind_global!(crate::ui::VectorStore, on_from_row, |c, w| c
        .vectors_from_row(&w));
    bind_global!(crate::ui::VectorStore, on_similar, |c, w| c
        .vectors_similar(&w));
    bind_global!(crate::ui::VectorStore, on_check_recall, |c, w| c
        .vectors_recall(&w));
    bind_global!(crate::ui::VectorStore, on_drop_index, |c, w, col, m| {
        c.vectors_drop_index(&w, col, m);
    });
    bind_global!(crate::ui::VectorStore, on_load_map, |c, w| c
        .vectors_map(&w));
    bind_global!(crate::ui::VectorStore, on_pick_label, |c, w, i| {
        w.global::<crate::ui::VectorStore>().set_label_column(i);
        c.vectors_map(&w);
    });
    bind_global!(crate::ui::VectorStore, on_map_pick, |c, w, i| c
        .vectors_map_pick(&w, i));
    bind_global!(crate::ui::VectorStore, on_search, |c, w| c
        .vectors_search(&w));
    bind_global!(crate::ui::VectorStore, on_create_index, |c, w, col, m| {
        c.vectors_create_index(&w, col, m);
    });
    bind_global!(crate::ui::VectorStore, on_open_sql, |c, w| c
        .vectors_open_sql(&w));
    bind_global!(crate::ui::SearchStore, on_toggle, |c, w, i| c
        .search_toggle(&w, i));
    bind_global!(crate::ui::SearchStore, on_search, |c, w| c.search_run(&w));
    bind_global!(crate::ui::SearchStore, on_open_sql, |c, w| c
        .search_open_sql(&w));
    bind_global!(
        crate::ui::SearchStore,
        on_copy_cells,
        |c, w, r1, c1, r2, c2, h| {
            c.search_copy(&w, r1, c1, r2, c2, h);
        }
    );
    bind_global!(
        crate::ui::VectorStore,
        on_copy_cells,
        |c, w, r1, c1, r2, c2, h| {
            c.vectors_copy(&w, r1, c1, r2, c2, h);
        }
    );

    bind!(on_filter_changed, |c, w, text| {
        c.tree_filter.replace(text.to_string());
        c.index_columns(&w);
        c.publish(&w);
    });
    bind!(on_select_node, |c, w, id| c.select_node(&w, id.as_str()));
    {
        let weak = window.as_weak();
        let c = Rc::clone(&controller);
        window
            .global::<crate::ui::EditorWrap>()
            .on_cols_changed(move || {
                if let Some(w) = weak.upgrade() {
                    super::publish_editor(&w, &c.sql.borrow());
                }
            });
    }
    bind!(on_duplicate_server, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.duplicate_server(&w, id);
        }
    });
    bind!(on_import_servers, |c, w| c.import_servers(&w));
    bind!(on_export_servers, |c, w| c.export_servers(&w));
    bind_global!(crate::ui::PaletteStore, on_search, |c, w, query| {
        c.palette_search(&w, query.as_str());
    });
    bind_global!(crate::ui::PaletteStore, on_run, |c, w, index| {
        c.palette_run(&w, usize::try_from(index).unwrap_or(0));
    });
    bind!(on_favourite_save, |c, w| c.favourite_save(&w));
    bind_global!(crate::ui::RecordStore, on_step, |c, w, by| c
        .record_step(&w, by));
    bind_global!(crate::ui::RecordStore, on_copy_json, |c, w| c
        .record_copy_json(&w));
    window
        .global::<crate::ui::GridHelp>()
        .on_part(|text, which| super::record_view::date_part(text.as_str(), which));
    window
        .global::<crate::ui::GridHelp>()
        .on_with_date(|text, y, m, d| super::record_view::with_date(text.as_str(), y, m, d).into());
    {
        let handler = Rc::clone(&controller);
        window.global::<crate::ui::DragText>().on_make(move |id| {
            let mut data = slint::DataTransfer::default();
            let name = handler.drag_name(id.as_str());
            if !name.is_empty() {
                data.set_plain_text(name.into());
            }
            data
        });
        window
            .global::<crate::ui::DragText>()
            .on_text(|data| data.plain_text().unwrap_or_default());
    }
    bind_global!(crate::ui::DragText, on_dropped, |c, w, text, line, col| {
        c.drop_into_editor(
            &w,
            text.as_str(),
            usize::try_from(line).unwrap_or(0),
            usize::try_from(col).unwrap_or(0),
        );
    });
    bind!(on_menu_open_sub, |c, w, parent| c
        .menu_open_sub(&w, parent.as_str()));
    bind!(on_tree_key, |c, w, key| c.tree_key(&w, key.as_str()));
    bind!(on_toggle_node, |c, w, id| c.toggle_node(&w, id.as_str()));
    bind!(on_open_node, |c, w, id| c.open_node(&w, id.as_str()));
    bind!(on_refresh_tree, |c, w| c.refresh_tree(&w));
    bind!(on_collapse_tree, |c, w| {
        c.tree.borrow_mut().collapse_all();
        c.publish(&w);
    });
    bind!(on_inspector_action, |c, w, label| c
        .inspector_action(&w, label.as_str()));

    bind!(on_pick_part, |c, w, index| {
        if let Ok(index) = usize::try_from(index) {
            c.pick_part(&w, index);
        }
    });
    bind!(on_sql_caret, |c, w, at| {
        if let Ok(at) = usize::try_from(at) {
            c.reveal_at(&w, at);
        }
    });
    bind!(on_grid_column_moved, |c, w, from, to| {
        if let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) {
            c.column_moved(&w, super::grid_view::Which::Query, from, to);
        }
    });
    bind!(on_data_column_moved, |c, w, from, to| {
        if let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) {
            c.column_moved(&w, super::grid_view::Which::Data, from, to);
        }
    });
    bind!(on_grid_find, |c, w, text, mode| c.grid_find(
        &w,
        super::grid_view::Which::Query,
        &text,
        &mode
    ));
    bind!(on_data_grid_find, |c, w, text, mode| c.grid_find(
        &w,
        super::grid_view::Which::Data,
        &text,
        &mode
    ));
    bind!(on_outline_search, |c, w, t| c.outline_filter(&w, &t));
    bind!(on_outline_pick, |c, w, i| {
        if let Ok(i) = usize::try_from(i) {
            c.outline_pick(&w, i);
        }
    });
    bind!(on_values_search, |c, w, t| c.values_search(&w, &t));
    bind!(on_values_toggle, |c, w, i| {
        if let Ok(i) = usize::try_from(i) {
            c.values_toggle(&w, i);
        }
    });
    bind!(on_values_all, |c, w, on| c.values_all(&w, on));
    bind!(on_values_apply, |c, w| c.values_apply(&w));
    bind!(on_values_close, |c, w| c.values_close(&w));
    bind!(on_script_start, |c, w| c.script_start(&w));
    bind!(on_script_stop, |c, w| c.script_stop(&w));
    bind!(on_script_close, |c, w| c.script_close(&w));
    bind!(on_script_edit, |c, w| c.script_edit(&w));
    bind!(on_poll_progress, |_c, w| {
        let (done, total) = crate::progress::get();
        w.set_run_done(i32::try_from(done).unwrap_or(i32::MAX));
        w.set_run_total(i32::try_from(total).unwrap_or(i32::MAX));
    });
    bind!(on_edit_command, |c, w, cmd, text, anchor, caret| {
        c.edit_command(
            &w,
            cmd.as_str(),
            text.as_str(),
            usize::try_from(anchor).unwrap_or(0),
            usize::try_from(caret).unwrap_or(0),
        );
    });
    bind!(on_sql_edited, |c, w, text, caret| {
        c.sql_edited(&w, text.as_str(), usize::try_from(caret).unwrap_or(0));
    });
    bind!(on_complete_request, |c, w, text, caret| {
        c.show_completions(&w, text.as_str(), usize::try_from(caret).unwrap_or(0));
    });
    bind!(on_complete_accept, |c, w, index| {
        if let Ok(index) = usize::try_from(index) {
            c.accept_completion(&w, index);
        }
    });
    bind!(on_complete_cancel, |c, w| c.close_completions(&w));
    bind!(on_run_script, |c, w| c.run_script(&w));
    bind!(on_explain_current, |c, w, cursor, anchor| c
        .explain_current(&w, cursor, anchor));
    bind!(on_prompt_accept, |c, w| c.prompt_accept(&w));
    bind!(on_prompt_cancel, |c, w| c.prompt_cancel(&w));
    bind!(on_run_current, |c, w, cursor, anchor| c
        .run_current(&w, cursor, anchor));
    bind!(on_stop_script, |c, w| {
        let _ = &w;
        c.stop();
    });
    bind!(on_txn, |c, w, statement| c.run(
        &w,
        RunKind::Txn,
        vec![statement.to_string()]
    ));
    bind!(on_grid_sort, |c, w, column| {
        if let Ok(column) = usize::try_from(column) {
            c.grid_sort(&w, column);
        }
    });
    bind!(on_grid_cell, |c, w, row, column| {
        if let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) {
            c.grid_cell(&w, row, column);
        }
    });
    bind!(on_grid_close_cell, |c, w| {
        let _ = c;
        w.set_cell_open(false);
        w.set_grid_selected_row(-1);
        w.set_grid_selected_col(-1);
    });
    // ── Grids: widths, copy, and editing a Query result ──
    bind!(on_grid_column_resized, |c, w, column, width| {
        if let Ok(column) = usize::try_from(column) {
            c.column_resized(&w, Which::Query, column, width);
        }
    });
    bind!(on_grid_column_fit, |c, w, column| {
        if let Ok(column) = usize::try_from(column) {
            c.column_fit(&w, Which::Query, column);
        }
    });
    bind!(on_data_column_resized, |c, w, column, width| {
        if let Ok(column) = usize::try_from(column) {
            c.column_resized(&w, Which::Data, column, width);
        }
    });
    bind!(on_data_column_fit, |c, w, column| {
        if let Ok(column) = usize::try_from(column) {
            c.column_fit(&w, Which::Data, column);
        }
    });
    {
        // Hit-testing for drag selection: answered on the spot, from the column models.
        let weak = window.as_weak();
        window.on_grid_col_at(move |x| {
            weak.upgrade()
                .map_or(0, |w| Controller::col_at(&w, Which::Query, x))
        });
        let weak = window.as_weak();
        window.on_data_col_at(move |x| {
            weak.upgrade()
                .map_or(0, |w| Controller::col_at(&w, Which::Data, x))
        });
    }
    bind!(on_grid_action, |c, w, name, r1, c1, r2, c2| {
        c.grid_action(&w, Which::Query, name.as_str(), [r1, c1, r2, c2]);
    });
    bind!(on_data_grid_action, |c, w, name, r1, c1, r2, c2| {
        c.grid_action(&w, Which::Data, name.as_str(), [r1, c1, r2, c2]);
    });
    bind!(on_grid_paste, |c, w, row, column, text| {
        if let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) {
            c.paste(&w, Which::Query, row, column, text.as_str());
        }
    });
    bind!(on_data_paste, |c, w, row, column, text| {
        if let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) {
            c.paste(&w, Which::Data, row, column, text.as_str());
        }
    });
    bind!(on_grid_cell_commit, |c, w, row, column, text| {
        if let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) {
            c.result_set(&w, row, column, edits::Value::Text(text.to_string()));
        }
    });
    bind!(on_grid_cell_apply, |c, w, text| {
        if let Some((row, column)) = Controller::result_selected(&w) {
            c.result_set(&w, row, column, edits::Value::Text(text.to_string()));
        }
    });
    bind!(on_grid_cell_set_null, |c, w| {
        if let Some((row, column)) = Controller::result_selected(&w) {
            c.result_set(&w, row, column, edits::Value::Null);
        }
    });
    bind!(on_grid_cell_revert, |c, w| c.result_revert(&w));
    bind!(on_grid_save, |c, w| c.result_save(&w));
    bind!(on_grid_discard, |c, w| c.result_discard(&w));
    bind!(on_pick_history, |c, w, index| {
        if let Ok(index) = usize::try_from(index) {
            c.pick_history(&w, index);
        }
    });
    bind!(on_data_sort, |c, w, column| {
        if let Ok(column) = usize::try_from(column) {
            c.data_sort(&w, column);
        }
    });
    bind!(on_data_cell, |c, w, row, column| {
        if let (Ok(row), Ok(column)) = (usize::try_from(row), usize::try_from(column)) {
            c.data_cell(&w, row, column);
        }
    });
    bind!(on_data_close_cell, |c, w| {
        let _ = c;
        w.set_data_cell_open(false);
        w.set_data_selected_row(-1);
        w.set_data_selected_col(-1);
    });

    bind!(on_data_apply_filter, |c, w, text| c
        .data_filter(&w, text.as_str()));
    bind!(on_data_prev, |c, w| c.data_page(&w, false));
    bind!(on_data_next, |c, w| c.data_page(&w, true));
    bind!(on_data_reload, |c, w| {
        if !c.data_has_unsaved(&w) {
            c.load_data(&w);
        }
    });
    bind!(on_data_add_row, |c, w| c.data_add_row(&w));
    bind!(on_data_delete_row, |c, w, first, last| {
        if let (Ok(first), Ok(last)) = (usize::try_from(first), usize::try_from(last)) {
            c.data_delete_row(&w, first.min(last), first.max(last));
        }
    });
    bind!(on_data_discard, |c, w| c.data_discard(&w));
    bind!(on_data_pick_sample, |c, w, p| c.data_pick_sample(&w, p));
    bind!(on_data_save, |c, w| c.data_save(&w));
    bind!(on_confirm_accept, |c, w| c.confirm(&w, true));
    bind!(on_tab_new, |c, w| c.new_tab(&w, None, ""));
    bind!(on_design_new, |c, w| c.design_new(&w, "public"));
    bind!(on_design_renamed, |c, w, schema, name| {
        c.design_change(&w, false, |spec| {
            spec.schema = schema.to_string();
            spec.name = name.to_string();
        });
    });
    bind!(on_design_field, |c, w, row, field, value| {
        if let Ok(row) = usize::try_from(row) {
            c.design_field(&w, row, field.as_str(), value.as_str());
        }
    });
    bind!(on_design_flag, |c, w, row, flag, on| {
        if let Ok(row) = usize::try_from(row) {
            c.design_flag(&w, row, flag.as_str(), on);
        }
    });
    bind!(on_design_add, |c, w| {
        c.design_change(&w, true, |spec| {
            spec.columns.push(designer::ColumnSpec {
                data_type: "text".to_owned(),
                nullable: true,
                ..designer::ColumnSpec::default()
            });
        });
        let last = c
            .design
            .borrow()
            .as_ref()
            .map_or(0, |d| d.spec.columns.len());
        w.set_design_selected(i32::try_from(last).unwrap_or(1) - 1);
    });
    bind!(on_design_remove, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, true, |spec| {
                if row < spec.columns.len() {
                    spec.columns.remove(row);
                }
            });
            w.set_design_selected(-1);
        }
    });
    bind!(on_design_set_type, |c, w, row, ty| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, true, |spec| {
                if let Some(col) = spec.columns.get_mut(row) {
                    col.data_type = ty.to_string();
                }
            });
        }
    });
    bind!(on_design_apply, |c, w| c.design_apply(&w));
    bind!(on_data_pick_tab, |c, w, id| c.page_pick_tab(&w, &id));
    bind!(on_data_open_code, |c, w, code| c.page_open_code(&w, &code));
    bind!(on_screen_picked, |c, w, _screen| {
        c.security_follow(&w);
        c.monitor_follow(&w);
        c.erd_follow(&w);
        c.compare_follow(&w);
    });
    bind!(on_cmp_pick_mode, |c, w, mode| c.compare_mode(&w, &mode));
    bind!(on_cmp_pick_side, |c, w, source, i| c
        .compare_side(&w, source, i));
    bind!(on_cmp_pick_part, |c, w, source, i| c
        .compare_part(&w, source, i));
    bind!(on_cmp_key_edited, |c, _w, key| c.compare_key(&key));
    bind!(on_cmp_run, |c, w| c.compare_run(&w));
    bind!(on_cmp_swap, |c, w| c.compare_swap(&w));
    bind!(on_cmp_toggle, |c, w, row, on| c.compare_toggle(&w, row, on));
    bind!(on_cmp_toggle_all, |c, w, on| c.compare_toggle_all(&w, on));
    bind!(on_cmp_open_script, |c, w| c.compare_open(&w));
    bind!(on_cmp_copy_script, |c, w| c.compare_copy(&w));
    bind!(on_cmp_transfer, |c, w| c.transfer_start(&w));
    bind!(on_erd_pick_schema, |c, w, schema| c
        .erd_pick_schema(&w, &schema));
    bind!(on_erd_select, |c, w, row| c.erd_select(&w, row));
    bind!(on_erd_open, |c, w, row| c.erd_open(&w, row));
    bind!(on_erd_drag, |c, w, row, dx, dy| c.erd_drag(&w, row, dx, dy));
    bind!(on_erd_relayout, |c, w| c.erd_relayout(&w));
    bind!(on_erd_export, |c, w| c.erd_export(&w));
    bind!(on_erd_searched, |c, w, text| c.erd_search(&w, &text));
    bind!(on_erd_reload, |c, w| c.erd_reload(&w));
    bind!(on_notify_listen, |c, w, ch| c.notify_listen(&w, &ch));
    bind!(on_notify_unlisten, |c, w, ch| c.notify_unlisten(&w, &ch));
    bind!(on_notify_send, |c, w, ch, payload| c
        .notify_send(&w, &ch, &payload));
    bind!(on_notify_clear, |c, w| c.notify_clear(&w));
    bind!(on_data_import, |c, w| c.import_start(&w));
    bind!(on_imp_set_delimiter, |c, w, d| c.import_delimiter(&w, &d));
    bind!(on_imp_set_sheet, |c, w, name| c.import_sheet(&w, &name));
    bind!(on_imp_set_header, |c, w, on| c.import_change(&w, |s| {
        s.header = on;
        true
    }));
    bind!(on_imp_set_empty_null, |c, w, on| c.import_change(&w, |s| {
        s.empty_null = on;
        true
    }));
    bind!(on_imp_toggle, |c, w, row, on| c.import_change(&w, |s| {
        if let Some(e) = usize::try_from(row).ok().and_then(|i| s.enabled.get_mut(i)) {
            *e = on;
        }
        false
    }));
    bind!(on_imp_cancel, |c, w| c.import_cancel(&w));
    bind!(on_imp_run, |c, w| c.import_run(&w));
    bind!(on_mon_toggle_pause, |c, w| {
        w.set_mon_paused(!w.get_mon_paused());
        c.monitor_tick(&w);
    });
    bind!(on_mon_edit_endpoint, |c, w| c.monitor_edit_endpoint(&w));
    bind_global!(crate::ui::MonitorStore, on_pick_interval, |c, w, i| {
        w.global::<crate::ui::MonitorStore>().set_interval(i);
        c.monitor_tick(&w);
    });
    bind_global!(crate::ui::MonitorStore, on_pick_server, |c, w, id| c
        .monitor_pick_server(&w, id));
    bind_global!(crate::ui::MonitorStore, on_filter_changed, |c, w| {
        c.monitor_fleet_publish(&w);
        c.monitor_chart(&w);
    });
    bind_global!(crate::ui::MonitorStore, on_pick_compare, |c, w, on| {
        w.global::<crate::ui::MonitorStore>().set_compare(on);
        c.monitor_chart(&w);
    });
    bind_global!(crate::ui::MonitorStore, on_pick_window, |c, w, i| {
        w.global::<crate::ui::MonitorStore>().set_window(i);
        c.monitor_chart(&w);
    });
    bind_global!(crate::ui::MonitorStore, on_pick_metric, |c, w, i| {
        w.global::<crate::ui::MonitorStore>().set_metric(i);
        c.monitor_chart(&w);
    });
    bind_global!(crate::ui::MonitorStore, on_cancel_session, |c, w, i| c
        .monitor_cancel(&w, i));
    bind_global!(crate::ui::MonitorStore, on_cancel_pid, |c, w, pid| {
        if let Ok(pid) = pid.parse::<i64>() {
            c.monitor_cancel_pid(&w, pid);
        }
    });
    bind_global!(crate::ui::MonitorStore, on_refresh_settings, |c, w| c
        .monitor_settings(&w));
    bind_global!(crate::ui::MonitorStore, on_copy_raw, |c, w| {
        let raw = w.global::<crate::ui::MonitorStore>().get_raw();
        let _ = &c;
        w.invoke_copy_text(raw);
    });
    bind!(on_mon_retry, |c, w| c.monitor_retry(&w));
    bind!(on_mon_refresh_xacts, |c, w| c.monitor_xacts(&w));
    bind!(on_mon_xact, |c, w, row, action| {
        if let Ok(row) = usize::try_from(row) {
            c.monitor_xact(&w, row, &action);
        }
    });
    {
        let weak = window.as_weak();
        let handler = Rc::clone(&controller);
        controller.monitor_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || {
                if let Some(w) = weak.upgrade() {
                    handler.monitor_tick(&w);
                }
            },
        );
    }
    bind!(on_sec_refresh, |c, w| c.security_reload(&w));
    bind!(on_sec_revert, |c, w| c.security_revert(&w));
    bind!(on_sec_apply, |c, w| c.security_apply(&w));
    bind!(on_sec_select_role, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.security_select_role(&w, row);
        }
    });
    bind!(on_sec_new_role, |c, w, name| c.security_new_role(&w, &name));
    bind!(on_sec_drop_role, |c, w| c.security_toggle_drop(&w));
    bind!(on_sec_rename_role, |c, w| c.security_rename_role(&w));
    bind!(on_sec_flag, |c, w, flag, on| {
        if let Ok(flag) = usize::try_from(flag) {
            c.security_flag(&w, flag, on);
        }
    });
    bind!(on_sec_join, |c, w, role| c.security_membership(
        &w,
        &role,
        Some(false)
    ));
    bind!(on_sec_leave, |c, w, role| c
        .security_membership(&w, &role, None));
    bind!(on_sec_admin, |c, w, role, on| c.security_membership(
        &w,
        &role,
        Some(on)
    ));
    bind!(on_sec_grant_cycle, |c, w, row, col| {
        if let (Ok(row), Ok(col)) = (usize::try_from(row), usize::try_from(col)) {
            c.security_grant(&w, Some(row), Some(col));
        }
    });
    bind!(on_sec_grant_row, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.security_grant(&w, Some(row), None);
        }
    });
    bind!(on_sec_grant_column, |c, w, col| {
        if let Ok(col) = usize::try_from(col) {
            c.security_grant(&w, None, Some(col));
        }
    });
    bind!(on_sec_select_table, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.security_select_table(&w, row);
        }
    });
    bind!(on_sec_rls, |c, w, row, on| {
        if let Ok(row) = usize::try_from(row) {
            c.security_rls(&w, row, on);
        }
    });
    bind!(on_sec_add_policy, |c, w| c.security_add_policy(&w));
    bind!(on_sec_remove_policy, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.security_remove_policy(&w, row);
        }
    });
    bind!(on_sec_policy_field, |c, w, row, field, value| {
        if let Ok(row) = usize::try_from(row) {
            c.security_policy_field(&w, row, &field, &value);
        }
    });
    bind!(on_design_index_field, |c, w, row, field, value| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, false, |spec| {
                if let Some(index) = spec.indexes.get_mut(row) {
                    match field.as_str() {
                        "name" => index.name = value.to_string(),
                        "columns" => index.columns = value.to_string(),
                        "predicate" => index.predicate = value.to_string(),
                        _ => {},
                    }
                }
            });
        }
    });
    bind!(on_design_index_unique, |c, w, row, on| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, false, |spec| {
                if let Some(index) = spec.indexes.get_mut(row) {
                    index.unique = on;
                }
            });
        }
    });
    bind!(on_design_fk_field, |c, w, row, field, value| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, false, |spec| {
                if let Some(fk) = spec.foreign_keys.get_mut(row) {
                    let value = value.to_string();
                    match field.as_str() {
                        "name" => fk.name = value,
                        "columns" => fk.columns = value,
                        "ref_table" => fk.ref_table = value,
                        "ref_columns" => fk.ref_columns = value,
                        "on_delete" => fk.on_delete = value,
                        "on_update" => fk.on_update = value,
                        _ => {},
                    }
                }
            });
        }
    });
    bind!(on_design_add_fk, |c, w| {
        c.design_change(&w, true, |spec| {
            let table = designer::ident(&spec.name);
            let n = spec.foreign_keys.len() + 1;
            spec.foreign_keys.push(designer::ForeignKeySpec {
                name: if table.is_empty() {
                    format!("fk_{n}")
                } else {
                    format!("{table}_fk_{n}")
                },
                on_delete: "NO ACTION".into(),
                on_update: "NO ACTION".into(),
                ..designer::ForeignKeySpec::default()
            });
        });
    });
    bind!(on_design_remove_fk, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, true, |spec| {
                if row < spec.foreign_keys.len() {
                    spec.foreign_keys.remove(row);
                }
            });
        }
    });
    bind!(on_design_add_index, |c, w| {
        c.design_change(&w, true, |spec| {
            let table = designer::ident(&spec.name);
            let n = spec.indexes.len() + 1;
            spec.indexes.push(designer::IndexSpec {
                name: if table.is_empty() {
                    format!("ix_{n}")
                } else {
                    format!("ix_{table}_{n}")
                },
                ..designer::IndexSpec::default()
            });
        });
    });
    bind!(on_design_remove_index, |c, w, row| {
        if let Ok(row) = usize::try_from(row) {
            c.design_change(&w, true, |spec| {
                if row < spec.indexes.len() {
                    spec.indexes.remove(row);
                }
            });
        }
    });
    bind!(on_design_reset, |c, w| {
        let original = c.design.borrow().as_ref().map(|d| d.original.clone());
        match original {
            Some(Some(before)) => {
                if let Some(state) = c.design.borrow_mut().as_mut() {
                    state.spec = before;
                }
                c.publish_design(&w, true);
            },
            Some(None) => c.design_new(&w, "public"),
            None => {},
        }
    });
    bind!(on_tab_select, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.activate_tab(&w, id);
        }
    });
    // A negative id is the tab in front (⌘W / Ctrl+W in the editor).
    bind!(on_tab_close, |c, w, id| {
        let id = u32::try_from(id).unwrap_or_else(|_| c.active_tab.get());
        c.close_tab_checked(&w, id);
    });
    bind!(on_tab_command, |c, w, command, id| {
        if let Ok(id) = u32::try_from(id) {
            c.tab_command(&w, &command, id);
        }
    });
    bind!(on_toggle_pin_part, |c, w| c.toggle_pin_part(&w));
    bind!(on_file_open, |c, w| c.file_open(&w));
    bind!(on_find_changed, |c, w, text, case| c
        .find_changed(&w, &text, case));
    bind!(on_find_step, |c, w, forward| c.find_step(&w, forward));
    bind!(on_replace_one, |c, w| c.replace_one(&w));
    bind!(on_replace_all, |c, w| c.replace_all(&w));
    bind!(on_format_sql, |c, w| c.format_script(&w));
    bind!(on_file_save, |c, w| c.file_save(&w, false));
    bind!(on_file_save_as, |c, w| c.file_save(&w, true));
    bind!(on_copy_row, |c, w| c.copy_query_row(&w));
    bind!(on_copy_all, |c, w| c.copy_query_all(&w));
    bind!(on_export_result, |c, w| c.export_query(&w));
    bind!(on_data_copy_row, |c, w| c.data_copy_row(&w));
    bind!(on_data_export, |c, w| c.data_export(&w));
    bind!(on_confirm_cancel, |c, w| c.confirm(&w, false));
    bind!(on_data_cell_apply, |c, w, text| c
        .data_cell_set(&w, edits::Value::Text(text.to_string())));
    bind!(on_data_cell_commit, |c, w, row, col, text| {
        if let (Ok(row), Ok(col)) = (usize::try_from(row), usize::try_from(col)) {
            c.data_cell_commit(&w, row, col, text.as_str());
        }
    });
    bind!(on_data_cell_set_null, |c, w| c
        .data_cell_set(&w, edits::Value::Null));
    bind!(on_data_cell_default, |c, w| c
        .data_cell_set(&w, edits::Value::Default));
    bind!(on_data_cell_revert, |c, w| c.data_cell_revert(&w));
    bind!(on_data_open_in_query, |c, w| c.data_open_in_query(&w));
    bind!(on_page_edit_structure, |c, w| {
        let node = c.page.borrow().clone();
        if let Some(node) = node {
            c.design_edit(&w, &node);
        }
    });
    bind!(on_page_refresh, |c, w| {
        let node = c.page.borrow().clone();
        if let Some(node) = node {
            c.info.borrow_mut().remove(&node.id());
            c.load_info(&w, &node);
            c.publish_page(&w);
        }
    });

    bind!(on_server_filter, |c, w, text, env| c
        .server_filter(&w, &text, &env));
    bind!(on_focus_server, |c, w, id| c.focus_server(&w, id));
    bind!(on_server_new_query, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.server_new_query(&w, id);
        }
    });
    bind!(on_pick_form_file, |c, w, which| c
        .pick_form_file(&w, &which));
    bind!(on_edit_server, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.edit_server(&w, id);
        }
    });
    bind!(on_remove_server, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.ask_remove_server(&w, id);
        }
    });
    bind!(on_connect_server, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.connect(&w, id);
        }
    });
    bind!(on_disconnect_server, |c, w, id| {
        if let Ok(id) = u32::try_from(id) {
            c.disconnect_checked(&w, id);
        }
    });
    bind!(on_save_server, |c, w| c.save(&w));
    bind!(on_test_connection, |c, w| c.test(&w));
    bind!(on_reset_form, |c, w| c.reset_form(&w));
    bind!(on_probe_finished, |c, w, state, message| {
        let _ = c;
        w.set_test_state(state);
        w.set_test_message(message);
    });

    // Editing any field invalidates the last test result: it was measured against different
    // parameters, and leaving it on screen would vouch for something never tried.
    let weak = window.as_weak();
    window.on_draft_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        clear_feedback(&window);
    });
}
