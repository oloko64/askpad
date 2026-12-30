# Interface

| Task | Start here |
|---|---|
| The editor of a request | [request_panel.rs](../../crates/askpad/src/request_panel.rs), [fields.rs](../../crates/askpad/src/fields.rs) (text fields and tables that know variables) |
| The text of a body, with its line numbers | `code_field` and `visible_lines` in [fields.rs](../../crates/askpad/src/fields.rs), for every body that is text. `gutter_width` and `paint_line_number` in [viewer.rs](../../crates/askpad/src/viewer.rs) give it the look of the response. `Tab::json_problem` has the line that is marked |
| The search in a body | [body_search.rs](../../crates/askpad/src/body_search.rs) (`BodySearch`, in `Tab::body_search`), drawn by `code_field`. See "Search" below |
| The response | [response_panel.rs](../../crates/askpad/src/response_panel.rs), [viewer.rs](../../crates/askpad/src/viewer.rs) for text, [picture_view.rs](../../crates/askpad/src/picture_view.rs) for images, [stream_panel.rs](../../crates/askpad/src/stream_panel.rs) for events, [sent_panel.rs](../../crates/askpad/src/sent_panel.rs) for the request that was sent |
| The filter of a JSON body, and the menu of a value | [json_filter.rs](../../crates/askpad/src/json_filter.rs). `Viewer::place` says which value was clicked or found |
| Folding objects and lists | [folding.rs](../../crates/askpad-core/src/folding.rs) (`Part`, `Folds`), `arrow_button` in [viewer.rs](../../crates/askpad/src/viewer.rs), `fold_menu` for both in [response_panel.rs](../../crates/askpad/src/response_panel.rs). See "Folding" below |
| Folding in the body of a request | [folded_body.rs](../../crates/askpad/src/folded_body.rs) (`FoldedBody`, in `Tab::folded_body`), `fold_button` in [request_panel.rs](../../crates/askpad/src/request_panel.rs). See "Folding" below |
| Tabs, their menu, drafts, unsaved changes | [tab.rs](../../crates/askpad/src/tab.rs), [tab_bar.rs](../../crates/askpad/src/tab_bar.rs). "Close others" is `App::close_others`, "Save all" is `App::save_all` |
| The line and the clock of a copy from the history | `history_line` in [request_panel.rs](../../crates/askpad/src/request_panel.rs), `clock` in [tab_bar.rs](../../crates/askpad/src/tab_bar.rs) |
| The list of collections and its menus | [sidebar.rs](../../crates/askpad/src/sidebar.rs) (`Action`), handled by `App::sidebar_action` |
| Small questions, such as names and "Save changes?" | [modals.rs](../../crates/askpad/src/modals.rs) (`Modal`), handled by `App::confirmed` and `App::answered` |
| Variables, headers, auth and certificates of a collection | [settings.rs](../../crates/askpad/src/settings.rs), [certificate_panel.rs](../../crates/askpad/src/certificate_panel.rs) |
| The settings of OAuth 2 and the state of a token | [token_panel.rs](../../crates/askpad/src/token_panel.rs), handled by `App::token_action` |
| Headers and auth of a folder | [folder_settings.rs](../../crates/askpad/src/folder_settings.rs), [app/folders.rs](../../crates/askpad/src/app/folders.rs) |
| "About…" and the check for updates | [about_window.rs](../../crates/askpad/src/about_window.rs), handled in [app/about.rs](../../crates/askpad/src/app/about.rs) |
| "Proxy…" | [proxy_window.rs](../../crates/askpad/src/proxy_window.rs), handled in [app/proxy.rs](../../crates/askpad/src/app/proxy.rs). See [proxy.md](proxy.md) |
| Deleted items | [deleted_window.rs](../../crates/askpad/src/deleted_window.rs), handled in [app/deleted.rs](../../crates/askpad/src/app/deleted.rs), also the question before a collection is deleted (`Modal::DeleteCollection`) |
| The history | [history_window.rs](../../crates/askpad/src/history_window.rs), handled by `App::history_action`. See "History" in [requests.md](requests.md) |
| The ⚙ menu, theme, size, whether built-in variables are suggested | [preferences.rs](../../crates/askpad/src/preferences.rs) (`Preferences` lives in the egui `Context`), colors in [theme.rs](../../crates/askpad/src/theme.rs) |
| The size of the window at the start | [window_size.rs](../../crates/askpad/src/window_size.rs), see [below](#the-size-of-the-window) |
| Keyboard shortcuts | `App::shortcuts` in [app.rs](../../crates/askpad/src/app.rs), the list in [preferences.rs](../../crates/askpad/src/preferences.rs), and the table in the README |
| Open a request by name | [quick_open.rs](../../crates/askpad/src/quick_open.rs), opened by `App::search_requests` for both the shortcut and the magnifying glass above the collections |
| Messages in the corner | [toasts.rs](../../crates/askpad/src/toasts.rs) |
| The dialogs of the system for choosing files | [dialogs.rs](../../crates/askpad/src/dialogs.rs), with `Purpose` in [app.rs](../../crates/askpad/src/app.rs) |

- The collections are always sorted by the name that is shown (`Workspace::sort`), without looking at upper and lower case, and then by their path. Their order can change with every action, so never keep an index into `Workspace::entries`: remember `Entry::root`. Folders and requests keep the order of the user.
- `App::start` opens a collection only if there is exactly one, also when the active tab belongs to one of several. `Workspace::open` (create, import, open) and `Workspace::reveal` open them later, and `App::scan_folder` leaves a new one closed if there are others. `Entry::reload` keeps what is open. Nothing of this is saved.
- Colors come from `theme.rs` and exist for dark and light. Look at both after a change.
- Every field and button needs a name for screen readers, with `accessible_name` if it has no text. The tests use the same names.
- A menu of the right mouse button also needs a button, such as "Value" next to "Filter", for the keyboard and screen readers. The menu of a tab has ✕ and shortcuts for this.
- `reveal_button` remembers a value for as long as the app runs. Where a secret must be hidden again, keep the state with the data, as `SentView` does.
- The bundled fonts have no icons. Symbols such as ⚙ come from the fonts of the system. If a symbol is not common, draw it, as `search_button` in `sidebar.rs` and `clock` in `tab_bar.rs` do.
- `consume_key` ignores an additional Shift. In `App::shortcuts`, check a shortcut with Shift before the same one without it.
- A texture is created once and kept, as in `PictureView`. It must not be larger than `max_texture_side`.
- egui offers a modal only the size that it had last, also after it was closed. A list at its end that got shorter cannot grow again without `min_scrolled_height`, as in `QuickOpen::show`. Windows with a row of buttons below the list do not have this problem, since that row keeps their height.
- Text that appears when a field loses the focus can move a button away during the click on it. Show it while the user types.
- The highlighted button is the safe choice. "Push anyway" and "Allow this server" are therefore never highlighted.

## The size of the window

`WindowSize` is what is saved, and `Watcher::watch` follows the window in every frame of `App::ui`.

- The size is in points of the system: points of egui times `zoom_factor`. `ViewportBuilder` takes the same, because the zoom is still 1 when the window is created. `the_size_stays_the_same_over_many_starts` checks this.
- It comes from `viewport_rect`, since Wayland does not tell `inner_rect`.
- A size counts only after it stayed the same for a moment, so dragging the edge writes nothing.
- While the window is maximized, only that is remembered, and the last normal size stays. Full screen changes nothing.
- X11 cannot maximize a window that is not visible yet, so `Watcher` asks again in the first frame. On macOS, egui knows only at the start whether the window is maximized, so `eframe::App::ui` asks the window itself.

## Folding

Folding only changes what `Viewer` draws. `Document` always has the whole text, so copying, saving and the line numbers do not know about it.

- `Document::foldable` finds the parts once, together with the rows, where the document is made. `Document::new` finds none, so a text that was made with it has no arrows. "Raw" uses it.
- `folding::json_parts` reads the brackets outside of strings, and `folding::yaml_parts` goes by the indentation. Both accept damaged text and do not call themselves for each level. Two parts never overlap, unless one is inside the other. `Folds` depends on that.
- A line has one arrow, for the outermost part that starts in it and ends in another line. The last line of a part stays if something else is in it, as in `}, {`.
- `Viewer::top` counts rows on the screen. Everything else uses rows of the document. `Folds::screen_row` and `Folds::document_row` lead from one to the other with a search in the gaps, which are found again only when something is folded or opened.
- Folding goes through `Viewer::change_folds`, which keeps the text at the top where it is.
- A click on the summary of a folded part, such as `… ] 128 items`, has the start of the part as its `Viewer::place`, but a selection that ends there has the hidden text too (`Viewer::offsets_at`).
- The current match of a search opens the parts around it (`Folds::reveal`).
- In a narrow panel, `fold_menu` gets a line of its own, or it would cover the tabs of the response.

The body of a request is folded in its editor. A `TextEdit` cannot hide lines, so it always has the whole text, and `Editor::layout` in `folded_body.rs` draws the hidden rows without a height. Never cut text out of the editor to hide it: a request would be sent or saved without it, and undoing would lose it.

- A hidden row keeps its characters (`hide`), because egui counts the place of the cursor with them. It has no mesh, so its glyphs must not point into one, or a selection over it panics.
- The rows here are whole lines (`folding::parts_of_lines`), not the rows of a `Document`, which splits long lines.
- `Editor::follow` compares the text in every frame, and once more when egui draws a text that was just typed. A part stays folded if its hidden bytes did not change. The others open, also when something else changes the body, such as "Format".
- The cursor is never in a hidden line (`Editor::follow_cursor`). The arrow keys jump over it, and a change there opens the part. Only a selection can end there, as after Ctrl+A. `the_cursor_is_never_in_a_hidden_line` tries this at random places.
- A search opens the parts around its match with `Editor::reveal`, one frame before it scrolls there.
- The editor needs Tab for itself. Escape leads out of it, and then Tab goes to the first arrow (`Editor::takes_focus`), because egui would start at the top of the window.
- "Fold all" keeps the line at the top (`Editor::keep_top`).
- JSON bodies, the variables of GraphQL, YAML in a text body and messages that start like JSON can be folded (`Code::folds`). The query of GraphQL is not JSON, so it has no arrows.
- `FoldedBody` remembers one editor. Another message has the same editor, so choosing one calls `FoldedBody::close`.

## Search

`search_bar` in [response_panel.rs](../../crates/askpad/src/response_panel.rs) is the bar for everything that is `Searched`: a `Viewer`, or an editor of a body. `find` in [document.rs](../../crates/askpad-core/src/document.rs) searches for both.

- `App::shortcuts` asks `BodySearch::open_at_cursor` first. It knows the editor that was used last, and what had the focus in it: the text or the search bar. Everywhere else, Ctrl+F searches the response.
- [matches.rs](../../crates/askpad/src/matches.rs) (`Matches`) has what was found, the current match, the text "2 of 7" and the color of the marks, for a `Viewer` and for an editor.
- A search gives bytes, and the text of egui counts characters. `Found::take_places` in [body_search.rs](../../crates/askpad/src/body_search.rs) counts them once for each new text. Never do this in every frame, because a body can have many MB.
- `Found::follow` compares the text in every frame, so everything that changes a body is noticed without telling the search.
- `code_field` draws the marks behind the text: it reserves a shape before the `TextEdit`, which has no background of its own, and fills it when the places are known.
- An editor has an id with its name. The usual ids of egui change when something appears above, and then the cursor and the focus are lost.
- A closed bar gives the focus back one frame later, or the editor gets the key that closed it.

## Add a window

1. Create a file with a struct and a `show` function that returns an `Outcome`. [folder_window.rs](../../crates/askpad/src/folder_window.rs) is a small example.
2. Add a field to `App`, draw it in `App::ui`, and add it to `App::has_window`, or shortcuts work behind it.
3. Handle the outcome in a file in `app/`.
