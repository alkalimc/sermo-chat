# Conversations in progress and follow-ups

## During a lookup

When a character needs time to look something up they may say so in the same model response that requests the lookup. Any spoken acknowledgement becomes its own message before the lookup runs. The client never synthesizes an acknowledgement or makes a special request to generate one. An ordinary answer can go straight to the user.

A private conversation with a character or the assistant can take new direction during a read-only lookup. The client records each new message normally. Until the next answer begins appearing, the active turn can use the new input, including its quote or attachment. It keeps the earlier question and completed tool results. An obsolete continuation still waiting on the endpoint is abandoned. The endpoint can continue working after the local reader disconnects. The client counts the interrupted request once and does not invent token figures.

The channel lock protects the conversation log. Each pending send has a separate receipt. The active turn checks the source row and its position before interrupting, reports success or failure to the waiting sender, and associates the final activity with the latest question. A late post whose row was withdrawn cannot interrupt another reply. The log stores tool outputs alongside their matching calls.

Once answer text is visible, later input waits for the next turn. Group routing, forwards, visits, regeneration and actions that change state keep their own ordering and permissions. A change of direction cannot silently undo an operation already performed. Regenerating the answer after a lookup uses the original exchange and latest applicable question. On failure the acknowledgement stays visible. A retry must target the question that failed.

## A commitment in a save

A character may use `follow_up` when both parties agree on a concrete time. The current conversation supplies a few open entries, ordered by due time, within its memory budget. The character can look up the remainder, set a time, move an existing entry by id, cancel it or mark it done. The assistant has its own reminder tool. Forwarded text and background events cannot authorize a new reminder. The interface does not schedule outgoing messages from the user.

- The tool stages a change. The final response commits it in the same transaction as the visible message. An interrupted or failed response must leave no new reminder.
- Rescheduling retires the previous entry. Repeating the same request does not transfer ownership of its reminder to another response. Deleting or rewinding a source retires pending work linked to it. Regeneration checks those links again.
- Follow-ups belong to the originating save and conversation. Renaming or copying a save carries its data. Reusing a save name never reuses its timers. A group commitment stays in that group. Departure, disabling a character and removing the conversation retire work that can no longer be delivered.
- Only an active client with that save open can deliver an incoming reminder. A due appointment can follow a recent chat. Availability, quiet hours, away mode, channel locks and local intensity still matter. An undelivered plan expires after 72 hours by default.
- An expiring claim prevents two clients from acting at once. Before publishing, the client checks the claim and current fact again. It withholds drafts and notifications if a second client changed or cancelled the plan. A released unsuccessful character attempt backs off for five minutes. A crashed client's claim expires after ten minutes.

Run `cargo test --locked -p agent --test guard --test flows` from `engine` for the scripted timing, cancellation, source and delivery checks.
