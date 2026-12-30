# Fluent icons of the Windows look

The interface icons "Follow desktop" shows on Windows 11. They come from
Microsoft's [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons),
release 1.1.348 (commit b9d852d0c2b4d4a8e3c23873b83afae8964d74e1), under the
MIT licence (`crates/xtask/licenses/fluentui-system-icons.txt`, listed in
`THIRD_PARTY_LICENSES.txt`). Each file is the Regular style at 16 px, or at
20 px where there is no 16 px one, unchanged; only its name is that of the
Adwaita icon it replaces. `-rtl` files are used in right-to-left languages.

To add one, copy the SVG file from that release and add its row here; a test
compares the table, the files and `INTERFACE` of `appearance/kept_icons.rs`.
The same test lists the icons that stay Adwaita's on purpose.

| File | Fluent icon | Why, if not obvious |
|---|---|---|
| `adw-entry-apply-symbolic.svg` | `ic_fluent_checkmark_16_regular` |  |
| `adw-entry-edit-symbolic.svg` | `ic_fluent_edit_16_regular` |  |
| `application-exit-symbolic-rtl.svg` | `ic_fluent_arrow_exit_16_regular` | Fluent has no mirrored form; not mirrored |
| `application-exit-symbolic.svg` | `ic_fluent_arrow_exit_16_regular` |  |
| `application-x-executable-symbolic.svg` | `ic_fluent_window_apps_16_regular` |  |
| `applications-graphics-symbolic.svg` | `ic_fluent_paint_brush_16_regular` | Personalisation in Settings |
| `changes-allow-symbolic.svg` | `ic_fluent_lock_open_16_regular` |  |
| `changes-prevent-symbolic.svg` | `ic_fluent_lock_closed_16_regular` |  |
| `chat-message-new-symbolic.svg` | `ic_fluent_comment_16_regular` | The file comment |
| `dialog-error-symbolic.svg` | `ic_fluent_error_circle_16_regular` |  |
| `dialog-password-symbolic.svg` | `ic_fluent_key_16_regular` |  |
| `dialog-question-symbolic.svg` | `ic_fluent_question_circle_16_regular` |  |
| `dialog-warning-symbolic.svg` | `ic_fluent_warning_16_regular` |  |
| `document-edit-symbolic.svg` | `ic_fluent_edit_16_regular` | Also "Rename": the name stands for both |
| `document-new-symbolic.svg` | `ic_fluent_document_add_16_regular` |  |
| `document-open-recent-symbolic.svg` | `ic_fluent_history_16_regular` |  |
| `document-open-symbolic.svg` | `ic_fluent_open_16_regular` | Explorer's "Open" |
| `document-preview-symbolic.svg` | `ic_fluent_panel_right_16_regular` | Quick view: Explorer's preview pane |
| `document-properties-symbolic.svg` | `ic_fluent_wrench_16_regular` | Explorer's "Properties" |
| `document-save-symbolic.svg` | `ic_fluent_save_16_regular` |  |
| `drive-harddisk-symbolic.svg` | `ic_fluent_hard_drive_16_regular` |  |
| `drive-removable-media-symbolic.svg` | `ic_fluent_usb_16_regular` | The USB sign |
| `edit-clear-all-symbolic.svg` | `ic_fluent_broom_16_regular` | Empty the trash |
| `edit-clear-symbolic-rtl.svg` | `ic_fluent_dismiss_16_regular` |  |
| `edit-clear-symbolic.svg` | `ic_fluent_dismiss_16_regular` | The cross Windows puts in text fields |
| `edit-copy-symbolic.svg` | `ic_fluent_copy_16_regular` |  |
| `edit-cut-symbolic.svg` | `ic_fluent_cut_16_regular` |  |
| `edit-delete-symbolic.svg` | `ic_fluent_delete_dismiss_20_regular` | Delete permanently; "delete" is the trash |
| `edit-find-replace-symbolic.svg` | `ic_fluent_text_replace_16_regular` |  |
| `edit-find-symbolic.svg` | `ic_fluent_search_16_regular` |  |
| `edit-paste-symbolic.svg` | `ic_fluent_clipboard_paste_16_regular` |  |
| `edit-select-all-symbolic.svg` | `ic_fluent_select_all_on_16_regular` |  |
| `edit-undo-symbolic-rtl.svg` | `ic_fluent_arrow_redo_16_regular` |  |
| `edit-undo-symbolic.svg` | `ic_fluent_arrow_undo_16_regular` |  |
| `emblem-ok-symbolic.svg` | `ic_fluent_checkmark_16_regular` |  |
| `folder-documents-symbolic.svg` | `ic_fluent_document_16_regular` |  |
| `folder-download-symbolic.svg` | `ic_fluent_arrow_download_16_regular` |  |
| `folder-music-symbolic.svg` | `ic_fluent_music_note_2_16_regular` |  |
| `folder-new-symbolic.svg` | `ic_fluent_folder_add_16_regular` |  |
| `folder-open-symbolic.svg` | `ic_fluent_folder_open_16_regular` |  |
| `folder-pictures-symbolic.svg` | `ic_fluent_image_16_regular` |  |
| `folder-publicshare-symbolic.svg` | `ic_fluent_people_16_regular` | The shared folder |
| `folder-remote-symbolic.svg` | `ic_fluent_folder_globe_16_regular` |  |
| `folder-symbolic.svg` | `ic_fluent_folder_16_regular` |  |
| `folder-sync-symbolic.svg` | `ic_fluent_folder_sync_16_regular` |  |
| `folder-templates-symbolic.svg` | `ic_fluent_document_multiple_16_regular` |  |
| `folder-videos-symbolic.svg` | `ic_fluent_video_16_regular` |  |
| `format-justify-left-symbolic.svg` | `ic_fluent_text_wrap_16_regular` | The viewer's line wrap |
| `go-down-symbolic.svg` | `ic_fluent_arrow_down_16_regular` |  |
| `go-home-symbolic.svg` | `ic_fluent_home_16_regular` |  |
| `go-jump-symbolic-rtl.svg` | `ic_fluent_folder_arrow_left_16_regular` |  |
| `go-jump-symbolic.svg` | `ic_fluent_folder_arrow_right_16_regular` | "Move" |
| `go-next-symbolic-rtl.svg` | `ic_fluent_arrow_left_16_regular` |  |
| `go-next-symbolic.svg` | `ic_fluent_arrow_right_16_regular` |  |
| `go-previous-symbolic-rtl.svg` | `ic_fluent_arrow_right_16_regular` |  |
| `go-previous-symbolic.svg` | `ic_fluent_arrow_left_16_regular` |  |
| `go-up-symbolic.svg` | `ic_fluent_arrow_up_16_regular` |  |
| `help-about-symbolic.svg` | `ic_fluent_info_16_regular` |  |
| `help-contents-symbolic.svg` | `ic_fluent_question_circle_16_regular` |  |
| `input-keyboard-symbolic.svg` | `ic_fluent_keyboard_16_regular` |  |
| `insert-link-symbolic.svg` | `ic_fluent_link_16_regular` |  |
| `list-add-symbolic.svg` | `ic_fluent_add_16_regular` |  |
| `list-drag-handle-symbolic.svg` | `ic_fluent_re_order_dots_vertical_16_regular` |  |
| `list-remove-symbolic.svg` | `ic_fluent_subtract_16_regular` |  |
| `media-eject-symbolic.svg` | `ic_fluent_arrow_eject_20_regular` |  |
| `media-optical-symbolic.svg` | `ic_fluent_cd_16_regular` |  |
| `network-server-symbolic.svg` | `ic_fluent_server_16_regular` |  |
| `network-workgroup-symbolic.svg` | `ic_fluent_globe_16_regular` | The network, as in Settings |
| `object-flip-horizontal-symbolic.svg` | `ic_fluent_arrow_swap_16_regular` | Swap panels, swap sides |
| `object-flip-vertical-symbolic.svg` | `ic_fluent_arrow_bidirectional_up_down_16_regular` |  |
| `object-rotate-right-symbolic.svg` | `ic_fluent_arrow_rotate_clockwise_16_regular` |  |
| `object-select-symbolic.svg` | `ic_fluent_checkmark_16_regular` |  |
| `open-menu-symbolic.svg` | `ic_fluent_navigation_16_regular` |  |
| `package-x-generic-symbolic.svg` | `ic_fluent_folder_zip_16_regular` |  |
| `pan-down-symbolic.svg` | `ic_fluent_chevron_down_16_regular` | Windows draws chevrons, not triangles |
| `pan-end-symbolic-rtl.svg` | `ic_fluent_chevron_left_16_regular` |  |
| `pan-end-symbolic.svg` | `ic_fluent_chevron_right_16_regular` |  |
| `pan-start-symbolic-rtl.svg` | `ic_fluent_chevron_right_16_regular` |  |
| `pan-start-symbolic.svg` | `ic_fluent_chevron_left_16_regular` |  |
| `pan-up-symbolic.svg` | `ic_fluent_chevron_up_16_regular` |  |
| `preferences-desktop-keyboard-shortcuts-symbolic.svg` | `ic_fluent_keyboard_16_regular` |  |
| `preferences-system-symbolic.svg` | `ic_fluent_settings_16_regular` |  |
| `process-stop-symbolic.svg` | `ic_fluent_dismiss_circle_16_regular` |  |
| `selection-mode-symbolic.svg` | `ic_fluent_checkbox_checked_16_regular` |  |
| `system-run-symbolic.svg` | `ic_fluent_play_16_regular` |  |
| `system-search-symbolic.svg` | `ic_fluent_search_16_regular` |  |
| `tab-new-symbolic.svg` | `ic_fluent_tab_add_20_regular` |  |
| `text-x-generic-symbolic.svg` | `ic_fluent_document_text_16_regular` |  |
| `text-x-script-symbolic.svg` | `ic_fluent_script_16_regular` |  |
| `user-bookmarks-symbolic.svg` | `ic_fluent_star_16_regular` | Explorer's favourites |
| `user-desktop-symbolic.svg` | `ic_fluent_desktop_16_regular` |  |
| `user-home-symbolic.svg` | `ic_fluent_home_16_regular` |  |
| `user-trash-symbolic.svg` | `ic_fluent_delete_16_regular` |  |
| `utilities-terminal-symbolic.svg` | `ic_fluent_window_console_20_regular` |  |
| `value-decrease-symbolic.svg` | `ic_fluent_subtract_16_regular` |  |
| `value-increase-symbolic.svg` | `ic_fluent_add_16_regular` |  |
| `view-dual-symbolic.svg` | `ic_fluent_layout_column_two_16_regular` |  |
| `view-filter-symbolic.svg` | `ic_fluent_filter_16_regular` |  |
| `view-fullscreen-symbolic.svg` | `ic_fluent_full_screen_maximize_16_regular` |  |
| `view-grid-symbolic.svg` | `ic_fluent_grid_16_regular` |  |
| `view-list-symbolic-rtl.svg` | `ic_fluent_text_bullet_list_rtl_16_regular` |  |
| `view-list-symbolic.svg` | `ic_fluent_text_bullet_list_ltr_16_regular` |  |
| `view-more-symbolic.svg` | `ic_fluent_more_horizontal_16_regular` | Explorer's "See more" |
| `view-refresh-symbolic.svg` | `ic_fluent_arrow_clockwise_16_regular` |  |
| `view-reveal-symbolic.svg` | `ic_fluent_eye_16_regular` |  |
| `view-sort-ascending-symbolic-rtl.svg` | `ic_fluent_arrow_sort_up_lines_16_regular` | Not mirrored |
| `view-sort-ascending-symbolic.svg` | `ic_fluent_arrow_sort_up_lines_16_regular` |  |
| `view-sort-descending-symbolic-rtl.svg` | `ic_fluent_arrow_sort_down_lines_16_regular` | Not mirrored |
| `view-sort-descending-symbolic.svg` | `ic_fluent_arrow_sort_down_lines_16_regular` |  |
| `window-close-symbolic.svg` | `ic_fluent_dismiss_16_regular` |  |
| `window-maximize-symbolic.svg` | `ic_fluent_maximize_16_regular` |  |
| `window-minimize-symbolic.svg` | `ic_fluent_subtract_16_regular` |  |
| `window-new-symbolic.svg` | `ic_fluent_window_new_16_regular` |  |
| `window-restore-symbolic.svg` | `ic_fluent_square_multiple_16_regular` |  |
| `x-office-calendar-symbolic.svg` | `ic_fluent_calendar_16_regular` |  |
| `zoom-fit-best-symbolic.svg` | `ic_fluent_zoom_fit_16_regular` |  |
| `zoom-in-symbolic.svg` | `ic_fluent_zoom_in_16_regular` |  |
| `zoom-out-symbolic.svg` | `ic_fluent_zoom_out_16_regular` |  |
