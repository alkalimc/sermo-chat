# Corpus pack developer guide

[Client setup](../README.md) · [Development](development.md) · [Plugins](plugins.md)

A **corpus pack** teaches `sermo` how to turn a MediaWiki site into a `.folio` database for the desktop and terminal clients. Start with the [source checkout](../README.md#source-checkout) and the [toy pack](../forge/tests/toypack/packs/toy/__init__.py).

| Layer | Responsibility |
| --- | --- |
| `forge/compiler/origo_compiler/` | MediaWiki harvesting, sync watermarks, record storage, build guards, indexing, `.folio` generation, benchmarks and reports |
| `forge/src/sermo_forge/` | Product configuration, CLI extensions, wording keys, model clients and persona synthesis |
| Your pack | Page selection and parsing, character identities, chunk headers, wording and optional persona prompts |
| `engine/core/folio` and `engine/core/index` | Read and search the compiled corpus. Neither client executes the Python pack. |

Always import `sermo_forge` in a product pack. The [Forge build](development.md#forge-and-ui) exposes the same namespace in an editable checkout and an installed wheel. The host takes its compiler from the pinned source tree.

## 1. Pack layout and discovery

A pack is a Python package at `packs/<name>/` exporting `PACK = Pack(...)` (`forge/compiler/origo_compiler/pack.py`):

```text
my-packs/
  packs/
    mywiki/
      __init__.py       # required: PACK = Pack(...)
      persona.py        # optional: GENERATOR = Generator(...)
      templates/*.md    # optional: NOTICE.md / ATTRIBUTION.md templates
```

From the product root, point `SERMO_PACKS` at the parent directory containing `packs/`. Run subsequent `./forge` examples from `forge/`.

```sh
cd forge
make install                              # Python 3.15 venv + editable install
export SERMO_PACKS=/path/to/my-packs
export SERMO_PACK=mywiki               # or pass --pack mywiki per command
./forge --help
```

The wrapper adds the pack parent to the Python path. Forge looks for `packs.<name>`, `sermo_packs.<name>` and `<name>` in that order. It reuses an existing `sermo-artifacts` directory in the workspace or creates one beside the product checkout. Use `--home` or `SERMO_FORGE_HOME` to select a different output root.

For an offline smoke test, run `make -C forge contract` from the product root. This builds the toy corpus and exercises both Rust readers. It requires `engine/core` in addition to the compiler checkout.

## 2. Minimal starter pack & workflow

Save this starter in `packs/mywiki/__init__.py`. Replace the example site, contact and category before syncing. The parser explicitly keeps short sections for the [offline test](#testing-parsers-offline).

```python
from collections.abc import Iterator
from sermo_forge.pack import (
    ChunkPolicy, ChunkTemplate, IdentityRules, InlineRules,
    Pack, PageContext, Route, SeedSet, WikiConfig,
)
from sermo_forge.records import Lore, Record


def parse_article(ctx: PageContext) -> Iterator[Record]:
    warnings: list[str] = []
    sections = ctx.clean.split_sections(ctx.wikitext, warnings, min_chars=1)
    if not sections:
        ctx.empty("page has no prose sections")
    for sec in sections:
        yield Lore(page=ctx.title, path=sec["path"], text=sec["text"], revid=ctx.revid)
    for w in warnings:
        ctx.warn(w)


PACK = Pack(
    name="mywiki",
    version="0.1.0",
    wiki=WikiConfig(
        api="https://wiki.example.org/api.php",
        contact="you@example.org",                  # sent in User-Agent; use a real contact
        source_url="https://wiki.example.org/wiki/{page}",
        revision_url="https://wiki.example.org/wiki/{page}?oldid={revid}",
    ),
    seeds=(
        SeedSet("articles", "Articles", "Category:Lore",
                enumerate=lambda wiki, _ctx: wiki.categorymembers("Category:Lore")),
    ),
    routes=(Route("articles", parse_article, label="lore", min_yield=0.4),),
    followups=(),
    inline=InlineRules(drop=frozenset({"navbox", "stub"})),
    identity=IdentityRules(resolve=lambda _pages, _roster: {}),
    chunking=ChunkPolicy(
        templates=(ChunkTemplate("lore", sources=("lore",), max_chars=900),),
        headers={"lore": "[lore] {page}{path}"},
    ),
)
```

### Standard development loop

```sh
./forge sync --dry-run                # 1. preview seed enumeration without fetching bodies
./forge sync                          # 2. fetch pages into .rawcache and run first build
./forge report inspect "Some Page"    # 3. inspect raw wikitext -> records -> units for one page
./forge build --no-samples            # 4. iterate quickly offline after editing parser rules
./forge build                         # 5. full offline build with samples/INDEX.md
./forge baseline accept               # 6. lock reviewed counts after reading samples/INDEX.md
./forge persona --probe               # 7. optional paid sample, up to 5 people plus a managed assistant
./forge persona                       # 8. optional paid run for all eligible subjects
```

Return to the product root in a separate shell and test the resulting `.folio` with the CLI.

```sh
export SERMO_FOLIO=/path/to/sermo-artifacts/mywiki/mywiki.folio
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo -- inspect
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo -- search "query terms" --top-k 6
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo -- chat
```

## 3. `Pack` fields overview

| Field | Type | Purpose | Toy pack (`packs/toy`) |
| --- | --- | --- | --- |
| `name`, `version` | `str`, `str` | Pack identifier and `major.minor.patch` version (`pack_version` in manifest). Bump `version` on user-visible corpus changes. | `"toy"`, `"1.0.0"` |
| `wiki` | `WikiConfig` | MediaWiki API endpoint, `contact` for `User-Agent`, rate limit, and URL templates. | `https://toy.invalid/...` |
| `seeds` | `tuple[SeedSet, ...]` | Closed sets of page titles to enumerate or hand-list (`roster=True` marks character pages). | `story`, `people` |
| `routes` | `tuple[Route, ...]` | Dispatches pages (by `seed`, plus optional `title` / `title_prefix`) to parser callables. | `parse_story`, `parse_prose` |
| `followups` | `tuple[Followup, ...]` | Discovers transcluded subpages whose titles are only known after reading a parent page. | `()` |
| `inline` | `InlineRules` | Deterministic template/macro flattening rules; unknown templates raise Guard G2 warnings. | `drop`, `text_param`, `content`, `literal`, `macros` |
| `identity` | `IdentityRules` | Maps alternate-form pages to canonical characters using explicit site signals. | `{{AltForm\|Alice}}` |
| `chunking` | `ChunkPolicy` | Retrieval unit templates, character budgets, context headers, labels, and separators. | `lore`, `dialogue`, `profile` |
| `roster` | `RosterRules` | Derives `birthday`, `topic_terms`, `faction`, and `reason` from merged dossier records. | `born`, `home`, `role` |
| `extensions` | `Mapping[str, Extension]` | Optional, public metadata for [plugin consumers](plugins.md#context). | Empty by default |
| `wording` | `Mapping[str, str]` | Supplies world terms and optional localized display values. | `host.name`, `user.title` |
| `holidays` | `tuple[Holiday, ...]` | Real-calendar dates (`YYYY-MM-DD`) mentioned in the per-turn context line and chat footer. | `New Day`, `Mid Day` |
| `scene_marker`, `year_offset`, `user_placeholder`, `stopwords` | runtime settings | Action-line delimiters (default `("*","*")`), `local_year - year_offset`, user name token (default `"{user}"`), query-side BM25 stopwords. | `("*","*")`, `100`, `"{user}"`, `("the","a")` |
| `tables`, `alias_pages`, `coverage` | harvest & report | Cargo table specs (`table -> fields`), dictionary-only pages (`title -> alias_kind`), `COVERAGE.md` rows. | unset |
| `figures`, `finding_notes`, `audit`, `tokenizer` | quality gates | `FIGURES.md` specs/targets, reviewed G1–G5 low-severity explanations, `figures --check` settings, token-count tokenizer. | 13 figures, 1 note |
| `publication`, `text` | provenance & l10n | App `credits` and notice metadata (`Publication`), plus localized report headings (`forge/compiler/origo_compiler/text.py`). | 2 `text` keys |

## 4. Harvesting: `WikiConfig`, `SeedSet`, `Followup`, and `tables`

### URL placeholders (`WikiConfig`)

- `source_url`, `history_url`: `{page}` is replaced with the page title.
- `revision_url`: `{page}` and `{revid}` are replaced.
- `avatar_url`: `{page}` (spaces replaced by `_`), plus `{md5_1}` and `{md5_2}` for MediaWiki hashed upload directories (first 1 and 2 hex digits of the MD5 of the final filename segment, e.g. `https://media.example.org/{md5_1}/{md5_2}/Avatar_{page}.png`). `player_avatar_url` and `host_avatar_url` support `{md5_1}`/`{md5_2}` without `{page}`.
- For content-addressed uploads or rectangular portraits, set `extensions={"sermo-avatars": Extension(1, persons={"Alice": {"url": "https://media.example.org/card.png", "crop": [20, 20, 160]}})}`. Each roster ID may supply a direct HTTPS URL and an optional square crop in source pixels `[left, top, side]` (side 1–2048). The client caches the crop as a PNG for both chat and notifications. Omit `crop` to keep the original. People without a valid override and clients without this extension use `avatar_url`. Builds require only the metadata. First display needs access to the image host.

### Enumerating pages (`SeedSet` and `Wiki`)

A `SeedSet` either lists `fixed=("Page A", ...)` (evaluated offline) or provides `enumerate=lambda wiki, ctx: ...`. Built-in `Wiki` helpers handle batching, `continue` cursors, `maxlag`, retries, and rate limiting:

- `wiki.categorymembers("Category:...")` -> `Iterator[str]`
- `wiki.embeddedin("Template:...", ns=0)` -> `Iterator[str]` (fast lookup of pages transcluding a template)
- `wiki.allpages(ns=0, redirects="only" | "nonredirects" | None)` -> `Iterator[str]`
- `wiki.cargo(table, fields)` -> `list[dict]` (or declare `Pack.tables={"story": "_pageName=page,arc"}` once so `forge` populates `ctx.rows("story")` for both enumerators and parsers)
- `wiki.paged(**params)` / `wiki.get(**params)` for custom MediaWiki API queries.

Key `SeedSet` flags:

- `roster=True`: pages represent character entries passed to `IdentityRules`.
- `fetch=False, corpus=False, alias_kind="redirect"` (or `"disambig"`): resolves redirects or disambiguation links during `scope` into `Alias` records without fetching page bodies.
- `discovered=True`: populated dynamically during fetch by a `Followup(of_seed="parent", seed="subpages", discover=fn)` when parent pages transclude content from uncategorized subpages.

## 5. Parsing pages: `Record` vocabulary, `PageContext`, and `InlineRules`

Parsers are pure functions `Callable[[PageContext], Iterable[Record]]` — no network or database access — so editing a parser only requires an offline `forge build`.

### The 10 record kinds (`sermo_forge.records`)

Every wiki decomposes into these fixed dataclasses:

| Record (`KIND`) | Key fields | Consumed by |
| --- | --- | --- |
| `Scene` (`"scene"`) | `page`, `category=""`, `group=""`, `source_ref=""`, `revid=None`, `source_page=""`, `title=""` | Metadata header for `dialogue` units (`scene == page`) |
| `Line` (`"line"`) | `scene`, `seq`, `text`, `kind="speech"`, `speaker=None`, `portrait=None`, `branch=None`, `brk=False` | `dialogue` chunk builder |
| `Choice` (`"choice"`) | `scene`, `seq`, `options=()`, `values=()`, `branch=None` | `dialogue` chunk builder (player replies / branch markers) |
| `Dossier` (`"dossier"`) | `page`, `fields={}`, `sections=()`, `items={}`, `revid=None` | `profile` chunk builder + `RosterRules` (`sections` = `({"title": ..., "text": ...},)`) |
| `Voice` (`"voice"`) | `page`, `subject`, `idx`, `text`, `title=""`, `trigger=""`, `condition=""`, `variant=""` | `voice` chunk builder + persona synthesis |
| `Lore` (`"lore"`) | `page`, `path` (`tuple[str, ...]`), `text`, `revid=None` | `lore` chunk builder |
| `Letter` (`"letter"`) | `page`, `body`, `sender=""`, `date=""`, `title=""` | `letter` chunk builder |
| `CharRef` (`"char_ref"`) | `page`, `name`, `description`, `group=""`, `source=""` | Coverage & character reference archive |
| `Term` (`"term"`) | `page`, `term`, `translations={}`, `category=""` | Glossary archive & query normalization |
| `Alias` (`"alias"`) | `alias`, `target`, `kind` | Folio `aliases` table + structural eval suite |

### `PageContext` and `Cleaner` helpers

Inside `def parse_xyz(ctx: PageContext)`:

- **Page data**: `ctx.title`, `ctx.wikitext`, `ctx.revid`, `ctx.seed`.
- **Empty pages**: call `ctx.empty("reason")` when a page legitimately produces zero records (e.g. a hub or no-script stub). Yielding nothing *without* calling `ctx.empty(...)` triggers a Guard G3 failure. Also list pure alias/glossary pages in `Pack.alias_pages={"Glossary": "term"}` and set `Route(..., names=True)`.
- **Warnings & Cargo rows**: `ctx.warn(detail, high=False)` logs Guard G2 findings; `ctx.rows(table)` / `ctx.row(table)` reads structured Cargo rows captured for `ctx.title`.
- **Wikitext cleaning (`ctx.clean`)**:
  - `ctx.clean.text(raw, warnings, lists=True)` — strips comments, tables, `<gallery>`, `<ref>`, parser functions (`{{#if:...}}`), resolves links and `InlineRules` templates, and appends any unknown template names to `warnings`. Pass `lists=False` on script lines where leading `*`/`#`/`:`/`;` are literal punctuation.
  - `ctx.clean.split_sections(wikitext, warnings, min_chars=1)` — splits wikitext by headings into `[{"path": ("Heading", "Subheading"), "text": "...", "at": offset}, ...]`, skipping subtrees in `InlineRules.drop_sections`.
  - `ctx.clean.tabs(wikitext)` — extracts `<div id="TabName" class="...">` panes when `InlineRules.tab_class` is set.
  - `ctx.clean.heading(raw, warnings)` and `ctx.clean.headings_at(body, offset)`.

### `InlineRules`

`InlineRules` is a closed template table:

- `drop`: `frozenset` of lowercase template names removed completely (`cite`, `navbox`).
- `text_param`: `{lowercase_name: index}` keeping one positional parameter (`{"ruby": 0, "color": -1}`).
- `content`: `{ExactOrCaseName: ContentSpec(positional=(1,), named=("body",), prefix=(0,))}` for templates that carry body prose with an optional qualifier prefix.
- `literal`: `{lowercase_name: "replacement" | callable(named_params_dict)}` for fixed expansions.
- `macros`: `((compiled_regex, replacement), ...)` run after template expansion (e.g. turning `${player}` into `"{user}"`), paired with `macro_shape` regex to catch leftover unexpanded macros.
- `letters`: character-class regex (e.g. `r"[\u4e00-\u9fff]"` or `r"[A-Za-z]"`) so Guard G3's `min_yield` measures prose letters in the target language rather than markup or filenames.

## 6. Identity, roster, and chunking

### `IdentityRules` and `RosterRules`

- `IdentityRules.resolve(pages, roster_titles)` returns `{alt_page_title: (canonical_title, form_kind)}`. Use **only explicit site signals** (templates, infobox links), never fuzzy string similarity.
- Optional `IdentityRules` hooks: `form_order={"alt": 1}`, `display_facet` (dossier field holding display name), `excluded(pages, roster, evidence)` (removes non-character pages unless they speak lines), and `portrait_key` / `portrait_loose` (links script sprite IDs to roster pages).
- `RosterRules` derives per-person metadata from `PersonSource` (merged `Dossier` fields/sections across forms): `birthday` (`"MM-DD"` or `None`), `topic_terms`, `faction`, and `reason` (a one-line quote from their material).

### `ChunkPolicy` and `ChunkTemplate`

Each `ChunkTemplate(name, sources, max_chars=900, target=0, max_span=0, shape="")` invokes one of five built-in builders (`shape`, defaulting to `name`): `"lore"`, `"dialogue"`, `"profile"`, `"voice"`, or `"letter"`.

- **`headers`**: per-template context line prepended to every unit for BM25 indexing and citations (e.g. `"[scene] {group} · {scene}{speakers}"`, `"[lore] {page}{path}"`, `"[file] {person}{section}"`).
- **`labels` and `separators`**: localized words (`subtitle`, `options`, `reply`, `card`, `branch`, `merge`, ...) and punctuation (`label`, `list`, `mark`, `form`, `quote`), falling back to `LABELS` and `SEPARATORS` in `pack.py`.
- **`kinds` trap**: `ChunkPolicy.kinds` maps `"speech"`, `"subtitle"`, and `"memoir"` to the exact strings your parsers write into `Line.kind` / `Dossier.items`. If your parser writes `kind="caption"` instead of `"subtitle"`, set `kinds={"subtitle": "caption"}` or caption formatting will never trigger.

## 7. Wording, holidays, and credits

### `Pack.wording`

The app embeds its own desktop, terminal, tool and model catalogs. The source locale selects the model catalog. The user's language setting selects the interface. A folio stores just the content vocabulary as a flat string map. Format 2 needs no additional files or language tables.

The field registry lives in [content.json](../engine/crates/api/src/content.json). Each field has one owner.

| Group | Source fields | Reader behavior |
| --- | --- | --- |
| Identity | `host.name`, `org.name`, `user.title` | Keep original values across languages when there is no translation |
| Localized | `user.you`, `person.noun`, `person.noun_plural`, `host.role`, `host.summary`, `clock.in_world` | Use source wording within its language, then built-in labels |
| Player biography | `user.summary`, `user.default`, `user.summary.<id>`, `user.label.<id>` | Prefer translated display text and retain the source when a translation is missing |
| Source | `locale`, `gender.facet`, `gender.female`, `gender.male`, `host.alias` | Describe the original source, facet values and aliases |
| World | `host.address`, `host.greeting`, `host.manner`, `world.meeting` | Supply voice, address and setting to the built-in model templates |

A game with one playable identity supplies a factual third-person biography in `user.summary`. For multiple playable identities, declare a complete `user.summary.<id>` for each and set `user.default` to one of their stable IDs. The shared game builder derives the base biography and its translations from this choice for older clients. Only the declared identities appear in the selector. Match the stable player portrait key to enable automatic selection. An optional `user.label.<id>` sets the display name for an existing variant. Translate this name without changing its ID. Older packs fall back to the ID. IDs have 1–48 letters, numbers, underscores or hyphens. A translation such as `i18n.en.user.summary.pilot` needs an inherited or local `user.summary.pilot`. A layer may translate an inherited identity before the family merges it. Forge validates the merged declaration.

Describe the player from another participant's perspective. Use stable facts about identity, affiliations, duties and relevant history. Include shared facts where relevant and distinguish the individual responsibilities of each playable identity. A preset must leave the player's personality, feelings, current listener and relationship to that listener open.

The current presets are authored in the packs. Keep the source identity and its display names stable across revisions. To prepare a model-assisted replacement for one declared profile, select relevant unit IDs from the same folio. Include independent evidence for the identity, its responsibilities and relevant events. Keep the evidence list and identity constant across the three commands.

```sh
forge report profile -p PACK --identity ID --source UNIT_A --source UNIT_B
forge report profile -p PACK --identity ID --source UNIT_A --source UNIT_B --draft draft.json
forge report profile -p PACK --identity ID --source UNIT_A --source UNIT_B --draft reviewed.json --check
```

Omitting `--identity` selects the declared default or, for a single protagonist, the base profile. These commands run offline and print JSON to standard output. The first prepares a structured request. The second builds a review request from a model's JSON answer. Each answer must repeat the target and give source IDs and matching language fields for every sentence. The target binds the pack, profile, locales and selected evidence. Neither previous profile text nor save data enters a request.

The review request includes the measured character counts for every language. The last command validates the reviewed answer and prints just the proposed wording. It rejects mismatched identities, missing language fields, unknown source IDs, obvious first or second person and invalid lengths. Check that the cited passages support each claim and that translations preserve its meaning before updating the pack. Only approved wording goes into the folio. Sources and model drafts stay with the maintainer.

A private session presents the speaker's persona, then the listener and their relationship, then the listener's profile. The client labels a preset as background and attributes a custom introduction to its author. A shared room may include a profile without assigning a listener.

The save keeps the identity ID and an optional user override. A custom name or introduction preserves the selected identity when the conversation resumes. Selecting another portrait updates the inherited biography while preserving custom text. An override needs at least four letters or numbers and at most 200 Unicode code points after trimming. The editor offers correction or a return to the preset. Missing presets in older folios leave the field optional. The model reads the source biography independently of the interface language.

Use the family builder to inherit shared defaults. It can derive repeated fields from existing names and source rules. Write only unique facts and genuine translations. Forge builds, metadata refreshes and browser previews share the same vocabulary function. For a custom adapter the equivalent input is

```python
from sermo_forge.host import vocabulary

wording = vocabulary(
    {"locale": "zh-CN", "org.name": "灯塔", "user.title": "{name}"},
    {"en": {"org.name": "The Lighthouse"}},
)
```

Forge flattens each translation to `i18n.<tag>.<field>`, for example `i18n.en.org.name`. Tags are lowercase with hyphens. The reader tries the exact locale, then parent tags, then the field fallback above. The supported UI languages are English and Simplified Chinese. Other translations may be carried in the same file. Only the first two groups accept translations. Partial translations are valid. The six fields in `wording_keys.txt` measure core coverage in reports.

Blank entries in older files behave like missing entries. Interface translations never select the language for checking model replies. For older files without a source locale the reader infers it from the segmenter and source terms.

Use `{name}` in `user.title` and `{year}`, `{month}`, `{day}`, `{time}` in `clock.in_world`. The greeting and manner can refer to `{user}` and `{host}`. Keep `user_placeholder` unexpanded in source text. Describe the host's identity, knowledge and voice. The engine controls permissions and which tools are available. The speaker decides how to respond.

The builder rejects unsupported fields and template slots. The reader ignores unrecognized optional entries. Add a content field in the registry and update the [checked projections](development.md#generated-contracts). Use versioned extensions for unrelated data. A reader capability that is essential to interpret a file needs an explicit requirement.

### Reviewing vocabulary

Declare a `word_defaults` callback on the highest applicable Wiki rule node. Return a mapping from target keys to `WordDefault(source, render)` rules. Explicit declarations win. Defaults resolve against the final merged fields, starting with the most specific node. A conversion may return `None` to try an earlier rule. A cycle stops the build.

Build and wording refresh write `reports/WORDING.md` beside the pack's other maintainer reports. Run `./forge report vocabulary -p <pack> --language en --check` to review the adapter offline without changing a folio. This checks all declared languages plus any requested ones. It shows field origins, overrides, dependencies and fallback paths. Missing translations and unconfirmed copies of the source fail the check. The report cannot assess translation accuracy. The provenance stays out of the distributed file.

### Fast wording refresh (`forge wording`)

Editing `wording`, `holidays`, `publication` (`credits`), or `wiki.host_avatar_url` does **not** require `forge build` (which clears personas). Stamp them into an existing `.folio` in place:

```sh
./forge wording
```

To preview pack wording in the browser, export it from `forge/` to the ignored UI file. Keep pack text out of commits.

```sh
./forge report wording ../frontend/ui/wording.local.json
(cd ../frontend/ui && pnpm install --frozen-lockfile && pnpm dev)
```

### Extension data

A pack can publish independent namespaces for consumers such as a voice selector, a captioner or a presentation controller. A namespace defines the meaning of its own data. Several plugins can read the same namespace. No plugin has to be installed to build, open or search the corpus.

For example, add the following after defining the toy `PACK`.

```python
from dataclasses import replace
from sermo_forge.pack import Extension

PACK = replace(PACK, extensions={
    "voice": Extension(
        version=1,
        defaults={"locale": "en"},
        persons={"Alice": {"profile": "keeper"}},
    ),
    "captions": Extension(
        version=1,
        defaults={"style": "plain"},
        persons={"Bob": {"label": "Harbour"}},
    ),
})
```

Use canonical roster IDs such as `Alice`. A display name or alternate page such as `Alice (Winter)` can change or refer to the same person. Forge rejects unknown IDs. For a large roster, `persons` also accepts a build-time function of [PersonSource](../forge/compiler/origo_compiler/pack.py). Return a small JSON object, or `None` to skip the person.

```python
def profile(person):
    if person.facets.get("home") == "North Cape":
        return {"profile": "coastal"}
    return None

voice = Extension(version=1, persons=profile)
```

- Names use `[a-z0-9][a-z0-9-]{0,31}`. Each namespace has a positive schema version (1 to 65535). Add optional fields compatibly. When their meaning changes, choose a new namespace version. The pack release and file format are independent.
- Each `defaults` object and each person object may occupy up to 4,096 bytes in the compiler's UTF-8 JSON encoding. The entire `extensions` entry is limited to 2 MiB. Use string keys, arrays, finite numbers, booleans, strings and null, with depth up to 12 below the object root. Encode integers outside the safe range ±(2^53 − 1) as strings.
- All records ship in the public artifact. Use logical IDs for locally installed resources. Exclude secrets, executable commands, media bytes and machine-specific paths. Treat values from downloaded corpora as untrusted data. The host never runs these values or adds them to model prompts or tool schemas automatically.
- A plugin requesting `extension = "voice"` receives `context.extension` with `namespace`, `version`, `defaults` and just the current person's `person` record. The two objects stay separate so the consumer defines fallback behavior. A missing person yields `person: null`. Missing or invalid data yields `extension: null`. See [context and usage examples](plugins.md#context).

A normal `./forge build` validates the data against the newly built roster. For static maps only, close clients using the file and run `./forge extensions` from `forge/` to replace the extension entry in an existing file of the same format, pack name and release. An empty mapping removes it. The update preserves personas and units, refreshes the build fingerprint and keeps a matching lexical cache usable. An error rolls back the change. A new fingerprint invalidates the derived model log cache on reopen. Stored messages and saves keep their format. `./forge wording` leaves extension data alone. Older files need no conversion.

### Replacing an open corpus

Publish a completed file by atomic replacement and reopen it in the app. Each open connection holds a read snapshot. Lazy readers check file identity, release and build fingerprint against the original selection and refuse a different build. Avoid editing an open SQLite file in place. A reader can hold a lock while it uses the old build.

### Chat and save compatibility

Pack identity, content release, chat client release and SQLite layout have separate meanings. Keep the pack name stable across releases. A pack may add either or both rules when its authors know the supported releases.

```python
from dataclasses import replace

PACK = replace(PACK, requires_app=">=1.2.0, <2.0.0", save_versions=">=1.0.0, <2.0.0")
```

Forge accepts up to 16 comma-separated comparisons using `=`, `>`, `>=`, `<` or `<=` and three unsigned decimal components. Each rule fits in 256 bytes. All comparisons must hold. The pack's own release must satisfy `save_versions`. Use `./forge build` to change these rules. A metadata refresh only replaces extension data.

The compiler writes the supplied rules as `chat_versions.app` and `chat_versions.saves` plus the `chat_versions` entry in the required capabilities list. Readers predating this capability refuse constrained packs. Unconstrained packs keep their existing format. Search has no chat session or save, so the shared reader checks the declaration and leaves client release matching to chat hosts.

| Check | Behavior |
| --- | --- |
| Client release outside `requires_app` | Refuse the pack in chat, including when the agent loads its own index. |
| Different save database schema | Require migration or a newer client. |
| Save bound to a different named pack | Reject the switch. Open the matching corpus or create a new save. |
| Pack release outside the saved range, or saved release outside the pack's range | Reject the switch. Both directions matter for downgrades. |
| Compatible release change or fingerprint change within a release | Offer a warning before loading. |
| Unbound save or missing historical fingerprint | Bind on successful use. A missing fingerprint alone causes no warning. |
| Optional plugin missing or incompatible | Continue without the plugin. See [plugin dependencies](plugins.md#release-dependencies). |

The version record in `save_meta` includes `app_version`, `pack`, `pack_version`, and optional `pack_range` and `pack_fingerprint`. The range is retained when opening with an allowed release lacking its own policy. A save stores no required plugin installation, executable path or secret. Names and fingerprints support compatibility decisions and cannot authenticate a publisher.

## 8. Guards, reports, and unit testing

Every `forge build` runs five automated guards; any **high-severity** finding or missed `FigureSpec.target` exits with status `1`:

| Guard | Catches |
| --- | --- |
| **G1** | Seed-set shrinkage against `BASELINES.json`, or stored vs produced record mismatches |
| **G2** | Unhandled templates, unexpanded macros, or parser `ctx.warn(...)` calls |
| **G3** | Silent zero-record pages (no `ctx.empty(...)`) or pages below `Route.min_yield` |
| **G4** | Identity resolution violations or roster shrinkage against `BASELINES.json` |
| **G5** | Unconsumed record kinds, empty/oversized chunks, or duplicate chunk spans |

Explain expected low-severity findings once with `FindingNote(guard, pattern, reason, page="")` so `guards.unattributed` stays at `0`.

### Testing parsers offline

Write fast `pytest` suites against representative wikitext snippets by constructing a `PageContext` directly (or seeding `FakeWiki` as in `forge/tests/conftest.py`):

```python
from sermo_forge.pack import PageContext
from sermo_forge.wikitext import Cleaner
from packs.mywiki import PACK, parse_article

def test_parse_article():
    ctx = PageContext(
        title="Harbour", wikitext="Lead text.\n== History ==\nFounded early.",
        revid=42, seed="articles", clean=Cleaner(PACK.inline), tables={},
    )
    records = list(parse_article(ctx))
    assert [r.text for r in records] == ["Lead text.", "Founded early."]
    assert records[1].path == ("History",)
    assert ctx.drain_warnings() == []
```

## 9. Personas (`persona.py`)

A roster character becomes interactive once the `.folio` `prompts` table holds a `system` slot for them (plus optional `tone`, `capability`, and picked `lines` slots). Characters with fewer than `persona.min_own_units` (default `1`) attributed speech units are skipped so the generator never invents a voice from third-person prose alone.

`./forge persona` calls the `persona` role in `$SERMO_HOME/settings.toml` (never falling back to `chat`), checks each reply against three gates (**meta leak**, **schema/token budget & user placeholder**, and **prescriptive capability/ignorance claims**), and caches raw replies in `<home>/<pack>/persona/raw/`. A full `forge build` recreates the prompt table. A subsequent `./forge persona` can restore matching cached entries and may make paid calls for missing or changed entries. Use `./forge persona --stale` to review changes offline. Adding `--regenerate` also clears voices that lost their last eligible speech without spending a model request on them.

The `--jobs` range is 1 to 5. Forge shares five simultaneous persona requests across processes using the same `SERMO_HOME`. Drafts, reviews and retries all count toward this limit. The operating system releases reservations when a worker exits.

To customize prompts, section labels, gate lexicons (`meta_terms`, `meta_patterns`, `prescriptive_patterns`, `user_name_patterns`), unit filters (`title_kinds`, `line_drops`), or per-character `Correction` overrides, define `GENERATOR = Generator(...)` in `packs/<name>/persona.py` (`sermo_forge.persona.Generator`; prompt placeholders: `{name}`, `{forms}`, `{material}`, `{prompt_tokens}`, `{prompt_chars}`, `{capability_chars}`, `{tone_min}`, `{tone_max}`, `{user_rule}`, `{user_placeholder}`).

For managed synthesis, `persona/budgets.py` sets Unicode character ceilings by language and field. Editors that review drafts receive their actual lengths. The limits include spaces and are independent of the token budget. Evidence determines how much is worth saying. A sparse source should never be padded to fit the available space.

| Language | Player biography | Roster voice | Each tone rule | Assistant public | Assistant private |
| --- | ---: | ---: | ---: | ---: | ---: |
| Chinese and Japanese | 140 | 280 | 68 | 120 | 80 |
| English and other current defaults | 320 | 620 | 155 | 280 | 180 |

Use `line_drops` for irrelevant lines in both recordings and conversation turns, including preceding context. Use `dialogue_voice` to identify multi-speaker recordings that cannot be credited to one person. For branching scenes, map header patterns to a common occasion in `PersonEvidence.scene_groups`. Multiple choices from the same occasion count once when assessing support for a habit. These filters leave searchable source units intact.

A game generator with a `SpeechStudy` and `review` uses its first request to select short spans of the character’s own speech. Forge looks up at most eight unique matches in the supplied material, keeping the speaker, occasion and immediate context within 680 characters of source text. The second request gets the full original material, these excerpts, the member list and the number of speech contexts. Optional ensemble and single-context guidance follows that metadata. It writes independently even if no span resolves. Unverified fragments never reach publication. Other generators retain draft review. Assistants use their own two fields and separate review.

When `identity_fields` are supplied, the final response contains only `system_prompt` and `tone_rules`. Forge derives the identity line and selects attributed quotations from the current folio on every write, restore and resume. When another voice borrows a label, map its exact scene ID to a tuple of labels in `excluded_speakers`. This excludes those lines from the attributed evidence for that scene only. Run `--stale` after changing attribution. The `example_drops` regular expressions exclude entire lines such as stage directions from the local examples while retaining the surrounding scene as evidence. The optional `example_titles` patterns favor at most two recordings per form within its existing allocation. The optional `example_features` patterns diversify up to a quarter of the sample using features supported in at least three contexts. Other recordings and story quotes still rotate within the same budget. Changing these patterns refreshes examples on resume without another call. Sparse evidence lowers the number of required observations. Register `listener_patterns` to reject a fixed addressee. A person's relationships can inform their voice. Only the current conversation determines whom they are addressing.

### Attributing words and addressing listeners

Use the shared game generator for each game in the workspace. A new game supplies source conventions and identity fields. The speaker's canonical identity, manner and quotations are independent of the current listener. The client binds the speaker and listener once in a direct chat's opening block. The current trust band sets the degree of candor without assigning a job, status or shared past. A group has no default listener. Only the addressed assistant receives its private form of address.

User trust starts at 100. By default the four inclusive display ranges are 0–49 (guarded), 50–99 (normal), 100–149 (strong trust) and 150–200 (deep trust). Direct chats use the displayed score at the start of a segment, including at 100. Existing prefixes stay fixed until the next segment. Routine gains taper towards both ends. Significant moments retain more weight and a hurt costs more at high trust. Replacing a reply or passing the floor between characters grants no extra user trust.

Changing a name or biography preserves the bond. After a conversation has begun, the former default title can identify the same user in old memories. A new name with a custom biography suppresses default titles and role-specific examples in the current address.

* Ordinary voice recordings and labelled dialogue need no extra extraction rules. For signed passages in a profile, letter or lore entry, use `PersonEvidence` with `SignedText`. Capture exactly one `speaker` in the title, header or passage. A passage also captures `words`. Optional `owner` must resolve to the same person. A conflicting signature or overlapping attribution is discarded. Use `spoken=False` for written sources. They can inform word choice but never qualify a speaker on their own or supply voice examples.
* `Addressing` captures a vocative in the `name` group. The pack's `user.you` supplies the default player title. Additional titles, suffixes and exclusions belong in the narrowest rule layer where they apply. A roster destination needs both a unique name and participation in the same dialogue unit. A signed assessment of a profile owner stays distinct from a direct quotation. No reverse edge or shared history is inferred.
* Forge stores at most two verbatim ranges per destination in optional `prompt_extras` rows keyed by speaker and `relations.v1`. Each JSON body contains `v=1` and optional `user` and `peers` entries. Each reference holds the kind, unit id, zero-based Unicode scalar offset and count. Bodies are limited to 64 KiB. The units already exist in the same folio. Older readers can ignore the table and older folios need no conversion. A direct chat binds this evidence in its opening block. A group hand-off resolves only the active speaker’s ranges for the member they answer, on a copy of this request. Collective replies to the player receive no peer ranges. The shared group log never stores these excerpts.
* A resume refreshes locally selected examples and ranges. If supplied units, speaker ranges or the member list change, or a source gains or loses its second speech context, review `--stale` before restoring. `--adopt` requires a cached reply with matching evidence and never calls the endpoint. Adding contextual references alone leaves model versions unchanged.

The evidence budget includes headings, source labels and prior turns. At a declared `context_window` of 65,536 tokens or more, Forge reserves at least one sixth of the window and caps the default material at 74,000 estimated tokens. A complete source that fits goes through unchanged. For managed cards under pressure, identity and recordings come first. A quarter of the dialogue sampling budget favors contiguous exchanges. A provisional dossier reservation and unused dialogue space are shared before admitting lower-priority background. No quota requires padding or duplicating evidence. The remaining space accommodates instructions, reasoning and the answer. Set `persona.material_tokens` and `persona.story_tokens` to reduce the limits, using their `request_` variants for per-request billing. Check any separate gateway byte limit. Token counts use the pack's reference counter or an estimate.

Set `synthesize_host=True` on a shared rule node to include one in-world assistant in full and probe runs. Use `--only host` to select it alone. Supply its identity, role, address, manner and greeting through source wording. Keep forms of address out of the manner. Only the name, role, manner, organization and meeting place can enter the assistant brief. Greetings and forms of address stay with the client. Optionally select attributed passages with `HostSource`. A designed assistant without attributed speech uses only its role description. The shared generator supplies the assistant prompt and output schema. Static assistant layers and custom assistant prompts are incompatible with this mode.

The assistant uses the same endpoint as the roster and a separate cache version. Only a validated pair replaces the public `in_world` and private `meta` slots. The greeting remains independent. The client supplies common behavior, limits the private layer to the assistant's own conversation and uses `host.manner` when the public layer is absent. Building, updating vocabulary and running reports never request personas.

For quick local experiments without rebuilding a `.folio`, the runtime also loads `$SERMO_HOME/prompts/<subject>.yaml` (`system`, `tone`, `capability`), overriding the `.folio` slots locally.

## 10. Reference: `.folio` format & optionality

The writer in `forge/compiler/origo_compiler/folio.py` creates a SQLite `.folio` with `format_version = 2`. `Folio::open` in `engine/core/folio` opens the file read-only. `engine/core/index` uses FTS5 BM25 over pre-segmented text and chooses the tokenizer named in `manifest.segmenter`. For a minimal corpus, implement the required row below and add optional data as needed.

| Requirement | Tables / keys | Without optional parts |
| --- | --- | --- |
| **Required** | `manifest` (`format_version = 2`), any listed `requires` (`neighbor_expand`), `chunks` (`id`, `ord`, `template`, `page`, `text`), `chunks_fts` (rowid = `ord`) | File is refused with an explicit error naming the missing part. |
| **Roster & personas** | `persons`, `unit_persons`, `prompts` (`system`, `tone`, `capability`, `lines`, host `in_world`/`meta`/`coldstart`) | Empty roster or read-only library entries; search and neutral host still work. |
| **Retrieval enrichment** | `aliases`, `cooccur`, `knowledge_scope`, `topic_terms`, `template_stats`, `chunks.span_*` | Plain global BM25 without alias expansion, first-hand boosts, or neighbor widening. |
| **Plugin data** | `extensions` | Plugins use their local defaults. |
| **Presentation** | `wording`, `holidays`, `credits`, `*_url_pattern`, `scene_marker`, `user_placeholder`, `clock.year_offset` | Neutral English defaults, initials instead of avatars, citations without links. |

## 11. Licence and distribution

- **Framework vs corpus**: `sermo` is Apache-2.0, which covers code only. Compiled `.folio` files inherit the copyright and licence obligations of their source material.
- **When in doubt, ship rules only**: if a source's text may not be redistributed, publish your Python pack (`packs/<name>/`) without `.folio`, `.archive`, or `.rawcache` so users run `forge sync` themselves. Never distribute `*.rawcache`.
- **Attribution and credits** come from your pack. Supply `packs/<name>/templates/{ATTRIBUTION,NOTICE}.md` and run `./forge report attribution`. Check `forge/compiler/origo_compiler/report/attribution.py` for placeholders such as `{SITE}`, `{PAGE_ROWS}` and `{BUILD_FINGERPRINT}`. Populate `Pack.publication` (`credit_by`, `credit_url`, `project_url`, `licence`) to display corpus credits on the app's About screen.

## Public catalogues

Use stable IDs for actions, locations, events, guest descriptions or outfits. The optional helper emits an ordinary `Extension`, so an existing folio and reader need no schema conversion.

```python
from sermo_forge.catalog import Entry, catalog

locations = catalog(1, [
    Entry("dock", "location", "North landing", {"floor": 1}),
], persons={"Alice": ["dock"]})
# Include {"locations": locations} in Pack.extensions.
```

The helper validates tokens, duplicates, references and the normal record size limits. The build checks person IDs against the shipped roster. `defaults.items` maps stable IDs to `{kind,name,fields}` and `persons[id].items` lists associated IDs. The catalogue is small public metadata. Keep executable content, asset files, user preferences and secrets out. Use a new extension version for incompatible field meanings. Plugins may require an exact schema set and request one approved [catalogue lookup](plugin-exchanges.md#events-and-scoped-queries).
