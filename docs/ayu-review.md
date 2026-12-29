# AyuGram interaction review

The macOS comparison covered AyuGram’s drawer, account editor, settings menus, chat appearance, advanced settings and the Shot preview for a selected public post. The [AyuGram Desktop source at b4ae06c](https://github.com/AyuGram/AyuGramDesktop/tree/b4ae06c3e4b9831027c863e5dbb0a70fe8b66404/Telegram/SourceFiles) supplemented floating Qt menus that were inaccessible to inspection. Sermo checks use Chromium and WebKit with synthetic conversations.

| Area | Decision in Sermo |
| --- | --- |
| Reply, quote, text copy | Keep reply and jump to source. Copy text copies the entire message. Use keyboard copy for a selection. Remove the separate command to ask someone about a phrase. |
| Edit, delete, send again | Keep resend with dependent-message handling and regenerate for the latest reply. No scheduled outgoing messages or rescheduling menu. |
| Forward, select, Shot | Preserve selection scroll position and header height. Shot puts the portrait on the final bubble in each run, on the right for the user and the left for incoming messages. Preview, copy and save share one PNG. Keep controls stationary, preserve scroll on redraw and hide private details immediately. Offer reply colours only for selected quotes. |
| Images, files, sources | Offer attachment actions by content and endpoint support. Keep source inspection. Speech, reactions, translations and remote message metadata need distinct product support. |
| Conversation menu | Keep profile, search, selection, notifications, pinning, read state and archiving where applicable. Membership and deletion follow local save semantics. Public topics, bot administration and polls have no local target. |
| Direct and assistant profiles | The title and panel button both toggle info. The conversation and the docked panel share one moving edge. Center the portrait and identity above Talk, Mute and Pin. Show shared groups and media only where they exist. Keep trust and plans on individual profiles. |
| Group info | Use the same action strip with Add people, Mute and Pin. Keep rename and photo editing next to their targets. Search members inline. Close the member card to return to the same list and query. |
| Shared content | Open photos, files and links inside the side panel. Select an item to locate the original message, including messages outside the initial history page. Load local photo thumbnails on demand. |
| Chat controls | Four chat palettes with nine accents remembered separately for each, large standalone emoji, a hover reply button and double-click reply. A text selection keeps the native copy action. Enter sends by default. Chat settings can switch to Cmd or Ctrl with Enter. |
| Left drawer | Profile, new group, people, saved messages, archived chats, settings, night mode and away state fit the local model. Calls, broadcast channels, server read receipts and ghost mode depend on Telegram services. |
| Account, privacy and notifications | The identity row, account entry and overflow action open the same editor. Keep per-chat mute, notification routing and optional idle locking with the existing save password. Place the lock inside the empty search field. Put the idle duration and optional session Touch ID inside Password. |
| Appearance, chat and animation | Keep theme, text size, reduced motion and compact rows. Retain stable header and portrait positions across chat changes. Only the pin rotates. |
| Folders and filters | Archive, search, pins and roster states cover the common local cases. Keep one roster comparator and exclude disabled members outside the roster. |
| Advanced and downloads | Network settings, cache, spelling, tray icon, badge, background operation and an optional macOS quit warning. Attachments are selected explicitly. |
| Language, scaling and power | Keep corpus and device language choices distinct. Respect platform scale and motion settings. Video acceleration, premium emoji and a call battery budget have no corresponding workload. |
| AyuGram preferences | Adopt compact menus, capture and useful diagnostics. Reports can be inspected and disabled. Avoid enabling automatic uploads or reproducing account-specific modification switches. |
| Help, premium, stars, gifts and business | Keep project diagnostics and help local. Exclude paid Telegram services. Use usage and intensity for local request control. |
| Sermo-specific settings | Preload saves in settings and show the forms together with the list. Sort by last write descending, then natural name. Retain corpus selection, save management, endpoint and model roles, tool protocol, add-ons, usage, quiet hours and memory. An incoming follow-up belongs to a character and its save. |

## Forwarding and source navigation

The desktop picker opens a draft above the recipient’s composer. One item shows its author and text. Several use the authors and a count. The preview can be cancelled or redirected, and a comment is optional. Favorites keeps a copy immediately. Outgoing bubbles align with the right edge, with a 34 px source button across a 14 px gap when a source is available. Saved copies use the original time and show the date for earlier days.

In the interactive terminal, `/forward 1 host` or a person’s name opens the corresponding draft. Use `/forward 1,3,2 host` to preview a batch in conversation order. Repeated entries appear once. A single `fav` saves immediately, while a batch such as `/forward 1,2 fav` opens a preview. Use Ctrl+S to send and Esc to cancel. After a partial failure the preview keeps only unsent items. Retrying skips the delivered comment and any successful copies. The original editor returns after completion or cancellation. Click **↩ Original** or choose a message with Ctrl+R and press Alt+Enter. The plain CLI keeps its immediate command behavior.

The optional source reference travels through subsequent copies. Verify the source against the save before exposing a jump. Older copies without a source remain readable. Disabled and deleted originals have no active link.

## Terminal settings

The terminal and desktop read the same theme order and color tokens. Changing presets within the active light or dark mode preserves automatic switching. Terminals without color support omit these controls. The desktop can use the OS accent color. The terminal uses the selected preset’s color.

F4 opens settings. Models and endpoints lists usable models from editable profiles. Pick a model for Chat or the assistant, or let the assistant use Chat’s selection. The terminal keeps the current reasoning preference. First run handles connection setup. Use `--folio <path>` at startup to choose a different corpus. A running terminal session retains its original corpus and save.

## Auto-lock

At 1280 × 771 logical content pixels the desktop passcode panel starts 32 px below the top, measures 431 × 464 with the two information bands, and uses a centered 282 × 330 duration dialog. Shorter windows scroll within the panel. The terminal renders the same actions in character cells with inline editing, keyboard navigation, and mouse targets. The terminal omits the macOS sensor.

AyuGram offers four durations and a custom clock. Sermo retains the existing Never option, the 15-minute initial setting, and a warning about unrecoverable saves. A custom duration requires Enter or OK so closing an unfinished edit leaves the previous preference intact.

## Page and keyboard review

- Settings use a common top edge and a scrollable interior. The desktop navigation stack slides in either direction for 210 ms. Reduced motion skips the transition. The terminal redraws on input and background events without an animation timer.
- Both interfaces expose local settings search, profile fields, quiet hours and the automatic lock duration. Tabbing past the custom clock preserves the preset. Account editing supports February 29 and rejects incomplete dates.
- Local archive search, the roster and the world log use a stable heading on desktop. Returning from a passage restores the result, its keyboard focus, filters and expanded result count. A save without a chat endpoint omits unavailable chat navigation.
- Search within a chat filters the conversation before the engine applies its result limit. The terminal can jump to recent messages and display older matches in full. A disabled contact stays manageable from the roster, while other surfaces omit the contact. Re-enabling restores access to saved history.
