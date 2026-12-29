# Usage and intensity

The two budgets cover characters and the assistant separately. Both record requests and the input, cached input and output tokens reported by the endpoint. Choose the measurement for each role in the endpoint's model editor. Characters default to requests, the assistant to tokens. A shared billing setting on an existing model remains its fallback.

| Intensity | Requests per rolling hour | Tokens per rolling hour |
| --- | ---: | ---: |
| Low | 20 | 60,000 |
| Middle | 40 | 120,000 |
| High | 80 | 240,000 |
| Ultra | Unlimited | Unlimited |

Each request contributes according to its billing mode when it ran. A token-based request with no usage packet counts as one request-equivalent and keeps the token count unknown. No price or currency is needed. The display is a local activity control. The provider determines charges.

The windows discard entries as they age past an hour. Daily totals, automatic visit schedules and both windows start fresh at 04:00 in the computer's local time zone. Direct user requests remain available. Ultra keeps daily pacing, availability and quiet hours. Analysis covers 7 or 30 days with breakdowns by role, feature, model and conversation.

**TODO** Recalibrate the provisional 3,000 tokens per request-equivalent after prompt and tool changes settle. The first six ordinary replies across three packs averaged 2,954 reported tokens. That small sample does not establish a general conversion.

## Latency

The first response has a 60-second allowance per streaming model request. A new tool continuation gets a new clock. The total allowance is 240 seconds per request by default. A response delivered as a single document uses the total allowance. The allowance does not predict how long a complete exchange will take.

An endpoint can accept a connection well before the first visible text. A tool result can also arrive before there is text to show. Diagnose those separately. Never include credentials, source prompts or private conversations in a timing report.
