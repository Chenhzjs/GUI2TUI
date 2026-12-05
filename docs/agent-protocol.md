# Development decision-client boundary

`cargo build --locked --bin gui2tui-agent` builds the development bridge with
the default `agent` feature. A Human TUI build with `--no-default-features`
excludes the bridge and the F7 workflow launcher.
It reads one JSON request per stdin line and writes one JSON response per stdout
line. Diagnostics use stderr. The same `TuiApplication`, semantic cache,
interaction scope, runtime generation and operation authority persist for the
connection; the client does not parse terminal rendering.

```sh
gui2tui-agent --session managed --app Firefox
```

Requests:

```json
{"command":"observe"}
{"command":"execute","observation_id":1,"operation_id":"op-12"}
{"command":"execute","observation_id":2,"operation_id":"op-16","parameter":"literal user text"}
{"command":"quit"}
```

Observe returns `ok` and an `observation` containing `version`,
`observation_id`, `session`, `generation`, `interaction_scope`, `partial`,
`nodes` and `operations`. Long operation display labels have a bounded preview
and explicit `label_partial`; canonical node labels, exact action names and
identities are preserved. Invalid parameters are rejected before delivery.
Node IDs and operation IDs belong to that
observation. `partial` preserves tree truncation; a snapshot does not claim
progressive Reader coverage. Password subtrees redact labels, descriptions
and values and expose no agent operations.

For each non-redacted in-scope node advertising public Text, observe reads the
complete public text rather than exporting the terminal's cached preview.
`value_source: "public_text"` and `value_complete: true` identify that read.
A failed read leaves `value: null`, `value_complete: false`, an explicit
`value_error` and `partial: true`; it never silently substitutes the preview.
This does not normalize provider text or expand write capabilities. Exact
operation preconditions still use the normal cache and fresh execution checks.

Operations reuse F3's public capability enumeration. Supported operation kinds
are `action` (exact advertised name), `replace_text` (string parameter),
`selection`, `adjust_value`, and `set_value` (finite number parameter). This
first boundary omits range-editing and text-selection reads. It does not offer
native raw keys or external resource handoff.

Execute consumes the stored observation on every attempt. It expires after
120 seconds and cannot be reused, including after an unknown result. Before
dispatch, GUI2TUI refreshes public Accessibility and checks exact target
identity, role, states, current value, ancestry, actions, capabilities, runtime
session, application generation and interaction scope. Unrelated node changes
do not grant or revoke target authority. The normal backend rechecks the
operation; runtime tickets reject retired publication. Writes use public
backend acceptance and authoritative readback. Whole-text editing preserves
its configured `--max-edit-bytes` budget and complete-text requirements.

A successful execute response contains a `receipt`. Named actions report
`accepted: true` when acceptance is established (`null` otherwise), separately from `effect: "unknown"`: delivery cannot prove the
application's task consequence. Text, selection and value writes report their
verified primitive readback, which is also distinct from overall task
completion. A numeric readback differing from the requested value reports
`effect: "unknown"` and `accepted: null`; the backend mutation result alone
does not establish delivery (for example, an out-of-range adjustment may be a
no-op). An unchanged or normalized value never confirms the requested effect.
Observe again to acquire fresh GUI state before the next decision.

Whole-text readback may additionally contain `text_evidence`. An operation-local
subscriber accepts public TextChanged events only from the exact validated
target after a baseline-reply serial fence. It must establish a complete literal
replacement; its projection using the event spans must exactly match fresh Text
readback with no intervening event. This handles public UTF-16 offset padding
without guessing from an application identity or from the requested value.
`text` then contains the verified literal, while `text_evidence.exposed_text`
preserves the unmodified Text response. Genuine U+FEFF remains literal content.
Missing, malformed, incomplete or inconsistent evidence cannot confirm a padded
readback. Receipts include final literal/exposed values and event spans, but omit
deleted/transient payloads. Observe node values remain the raw public values.

`ok: false` is an error, never an invitation to replay. Invalid protocol or
missing/consumed observation reports `delivery: "not_attempted"`. Rejections before dispatch also report `delivery: "not_attempted"`; the client
may obtain a new observation and ask for a new decision. Other
execution errors conservatively report `delivery: "unknown"`; the client must
not automatically retry. There is no durable cross-process exactly-once claim.
The stream is intended for a trusted local process, not an unauthenticated
network service. It contains non-secret GUI content and must be handled as
private task data.

The separate Jev integration is in `~/Document/Jev-Anything` in the local
workspace, with a generic CLI, explicit task-input candidates and real-browser
acceptance evidence. This bridge is a development source capability, not a
published GUI2TUI release protocol.

## Complete shared document (development, explicitly versioned)

`{"command":"observe_document"}` selects the complete-document observation
path. Its response version is `gui2tui.agent.document.v1`. The existing
`observe` command and `gui2tui.agent.v1` shape remain available. Either command
retires the previous observation. Both use the same `execute` command and
one observation-local execution registry; every execution attempt consumes
that observation, including invalid parameters or a non-invocable ID.

The new response serializes the current shared Rust `TuiDocument`: all legal
public nodes, complete Text payloads, known/unknown/unavailable relations,
content models and navigation, regions, commands, choices, scope boundaries,
source references, public operations and parameter domains. It does not use
terminal dimensions, viewport, Reader page, preview limits, primary-only root
selection or the Human LRU as its source inventory. `text_payloads` holds each
source's read result in this response; content blocks can reference it without
requiring expansion. `nodes.value` retains the semantic cache value separately
and is not a claim of complete Text.

For this document response, `nodes.value_complete` is `true` only when the
cached value is byte-equal to the same source's complete public Text payload
in this observation. It is `false` when those strings differ and `null` when
that comparison is unavailable. The cache value and complete Text both remain
unchanged; a missing flag is unknown, not confirmation of whole-text equality.
This is collected evidence, not an atomic snapshot or a task-completion claim.

Operation `label` and `label_provenance` serialize the shared core description:
public name, named semantic region with source IDs, or an explicit role fallback.
Human F3 uses this same description and public document ancestors, then adds
its compact presentation and action suffix. It does not obtain labels or hidden
ancestor payload from the Human scene or the unsanitized runtime cache.

Optional research annotations now use `tui.decision_annotations.v2` with
`context_representation: canonical_document_refs.v1`. Context ancestors and
joined endpoints contain `node_ref` IDs into this same response's complete
`nodes`. Public relation reads contain `relation_ref` IDs into `relations` by
source. A boundary-only ancestor with no public relation record retains its
inline `unknown` read. No second request or expansion is needed, and none of
the canonical node/relation payloads is removed. Cohorts, features, unresolved
peers and task-relevance status are unchanged. Research mode remains off by
default. The old frozen v1 annotation records remain valid historical inputs.

The additive `structures_version: "tui.document.structures.v1"` fields
`tables` and `virtual_collections` serialize the same organized structures used
by the Human content reader, excluding its cursor. Every owner, cell, item and
derived `label_source` refers to a public node in this response. Cell positions
state their origin: exact public TableCell evidence, semantic Row child order,
not requested, or unavailable. `table_position_reads` retains the actual public
read outcomes separately from any semantic-order fallback. Missing positions
do not remove cells. Spans remain null when unreadable; partial realized extents
do not establish logical totals. Public positions are addressing evidence, never
object identity or execution authority. Collection `current` and table cursor
`position` are Human state and are absent. Active-descendant acquisition is not
part of this observation vocabulary yet: its status is `not_collected`, rather
than a claim that the application has no active descendant.

`completeness.materialization` distinguishes `complete_for_available_payloads`
from `incomplete_build`; `observed_coverage` is independently
`complete_for_declared_scope`, `partial` or `unknown`. Missing reads, virtual
collections, unavailable fields and unresolved endpoints remain explicit. This
is completeness of the declared public acquisition vocabulary, not all native
interfaces or all future application content. Collection has a time interval
and `atomic_snapshot: false`.

Password subtrees are excluded before organization and serialization. Necessary
Window/Application/scope-owner boundary nodes have `boundary_only: true` and
carry identity/role/structure without labels, values, states or operations.
Scope ownership can differ from AX parentage, such as a sibling modal Dialog.
Outside-scope and redacted relation endpoints are explicit boundaries; unresolved
public references use opaque IDs with a payload status in `boundary_references`.
The wire response contains no raw callable backend objects or locators.

Operation labels have `label_provenance`: the full public name, a source-backed
shared region label, or an explicit role fallback. They do not use scene display
labels. Public Value domains retain current/min/max/step (including read-only
Value facts) or explicit unknown/unavailable status. Native Document metadata
probes retain per-field failures. Duplicate advertised action names remain in
source actions with `name_ambiguous`; no anonymous action is selected.

The shared document can describe existing Human range-edit and text-selection
operations while `agent_invocable: false` records that this development Agent
executor does not implement them. Submitting those IDs is `not_attempted` and
consumes the observation. Supported Agent actions keep the existing exact
identity, session/generation, scope, fresh precondition, ticket, acceptance and
readback chain. The document grants no independent authority. `unknown` is not
permission to replay; `not_attempted` requires a fresh observation and decision.

`timings` separates the AX walk/read groups, arena, capability qualification,
relations, full Text, Value domains, Document probes, shared organization and
Agent Value construction. Overlapping metadata/children request durations are
labelled sums and must not be added into wall latency. The complete observation
request does no Human scene/layout work; CLI startup still initializes the
existing application owner. JSON UTF-8 encoding and write/flush measurements
are emitted to stderr as `agent_jsonl_transport` diagnostics. New-document
receipts additionally report fresh-validation, delivery/readback and total
execute timing; timing does not establish task completion. Provider/model
latency is null when no provider ran. Human scene and render timing use existing
tracing diagnostics. This instrumentation does not claim an optimization.

The AT-SPI walk now schedules at most four independent sibling metadata reads
at a time, after obtaining the parent's public child list. The Agent CLI's
`--ax-read-concurrency 1..32` changes that scheduling bound (default `4`);
it never limits the output inventory. A batch completes before ordered DFS
assembly and identity allocation, so recursive levels do not multiply this
bound. Existing within-node reads and the 32-way complete Text reads retain
their own scheduling. Fresh execution checks, writes and authoritative readback
remain sequential in the existing authority chain.

Walk diagnostics add `metadata_nodes_read`, `metadata_discarded`,
`node_read_batches` and `node_read_peak`. Bounded read-ahead can read a sibling
later excluded by the node budget or a previously visited locator; its metadata
is counted and discarded without publication. Depth-limit `GetChildCount`
reads now also count in `children_requests` and `children_rpc_sum_ms`; older
diagnostics counted only `GetChildren` there. Summed metadata durations can
overlap across nodes as well as within one node. Observation remains non-atomic;
the read schedule grants no new capability or authority.

## Optional shared decision annotations (development research)

Both `gui2tui` and `gui2tui-agent` accept
`--decision-annotations off|relations|contrast` (default `off`). The shared
Rust `TuiDocument` stores one observation-owned result. The Human F3 detail
view consumes its stored hint text; complete-document serialization includes
its full `decision_annotations` object, version `tui.decision_annotations.v1`.
The existing v1 reader remains available; full representation experiments use
`observe_document`, not legacy preview/display labels.

`relations` adds complete per-operation ancestor records and public relation
joins, retaining unknown/unavailable/boundary status. `contrast` adds strict
role/public-label/action/parameter-domain cohorts, source-backed distinguishing
facts and unresolved peers. All public operations participate before client
literal expansion. Repeated advertised action names are marked unresolved and
never selected by an anonymous index.

The first method compares declared content membership, ancestry, public
relations, description, state and value features. It uses greedy source-pair
coverage with a fixed tie order; IDs are references/order for serialization,
not distinguishing semantic values. Unavailable facts are not known empty
sets. Its `task_relevance: not_evaluated` is intentional: a difference, even
one separating every source pair, does not establish the user's target.
Cohort non-membership is not a proof of unambiguous task identity. No nominee,
permission, readback success or model/task completion is produced.

Disabling annotations leaves the original facts and operation catalogue
unchanged. Rebuilding uses the new observation/session/generation/scope;
old annotation provenance cannot authorize an operation. Jev ignores only the
annotation's observation ID, along with other acquisition diagnostics, when
checking whether an unknown operation has changed GUI facts. It retains the
other annotations and all semantic/authority fields.

`timings.decision_annotations_ms` is a sub-interval of
`shared_organization_ms`, including the base wire projection used by this
prototype. Do not add both numbers as independent latency. The method remains
experimental and off by default; local correctness and engineering timing do
not establish a model decision benefit or human efficiency.

## Read-only source references (additive component)

`observe_document` retains `gui2tui.agent.document.v1` and adds the explicitly
versioned `source_identity.version: gui2tui.source_locator_refs.v1` component.
Its namespace is the current runtime session and application generation. Every
public document node has one opaque `locator_ref`, assigned to its exact
BackendLocator in that runtime generation. References survive snapshot node-ID
renumbering and are discarded on application invalidation. No raw locator or
hash of locator, label, body or secret is exposed. References are assigned only
to nodes retained by the existing document privacy/scope checks.

This is read-only provenance for comparing current public observations. It is
not logical data-item lifetime, an atomic snapshot, cross-process observation
sharing, task completion or execution authority. A virtualized/reused address
can refer to changed logical content. The typed serializer verifies the exact
public node set, locator/namespace match and unique references.

Execution continues to require a current observation and advertised operation
ID, its ticket, exact identity/scope/capability checks, backend acceptance and
authoritative readback. Supplying a locator_ref as operation_id grants nothing.
The shared TuiDocument organization and legacy v1 observe command are unchanged.

## Frozen public-projection annotation replay (research)

`cargo run --example replay_annotations -- --mode off|relations|contrast`
reads one complete exported public document on stdin and returns the explicitly
versioned `gui2tui.annotation_replay.v1` wrapper. It invokes the same Rust
organizer as Human/Agent annotations, with structural inventory/reference
checks. The wrapper contains the exact input-byte SHA256 and annotations only;
it does not connect to a GUI, create a runtime, issue a ticket or execute.

This permits paired research inputs with identical source facts, node/operation
IDs, scopes, payloads, parameter domains and observation provenance. A thin
research driver may attach the returned annotation to a copy of that exact
source document. Producer authenticity and privacy still come from the original
G2T export; structural replay validation is not producer authentication or new
execution authority. Old observations/renamed research IDs never become fresh
operations. The underlying feature/cohort/greedy rules and default off policy
are unchanged. Replay output is not task completion or a method-benefit claim.


### Selection state already satisfied (additive result v1)

Selection is a requested state, not an instruction to force another mutation.
After normal identity/scope/ticket checks, the backend can establish exact current
child membership and confirm `Selection.IsChildSelected` already equals the
requested boolean. It then sends no SelectChild/DeselectChild write. The
observation is still consumed. This is not an atomic-state guarantee or task
completion evidence.

The explicit response has `accepted: null`, `delivery: "not_attempted"`, and
`effect: "already_satisfied"`. Its readback includes
`selection_outcome_version: "gui2tui.selection-outcome.v1"`, the requested
`selected` boolean, `already_satisfied: true`, and `write_invoked: false`.
It must not be reported as an accepted backend write. A normal accepted write
retains `effect: "confirmed"` and has `write_invoked: true` in this versioned
Selection readback. Actual rejections/timeouts are not converted into success.

A compatible client validates this no-write result against the current
operation/observation and requested boolean, observes again, and makes a new
decision. It does not infer task completion or replay an uncertain write. Older
clients that stop on null acceptance continue to stop conservatively.


## Public named-action explanations

Complete document v1 operations may additionally carry
`action_semantics.version = "gui2tui.action-semantics.v1"`. This optional,
backward-compatible explanation comes from the same Rust helper used by Human
F3 results/details. It preserves the exact operation `name`, ID, target,
parameter domain and invocation capability.

`effect_semantics: "provider_defined"` describes the action contract, not the
result of an execution. Provider descriptions/keybindings are explicitly marked
as public source metadata. They do not authorize key delivery. The G2T display
label and note are grounded in public role/action metadata and confer no new
capability. In particular, `activate` on a text input is shown as `Input action:
activate`, with a note that submission/navigation is not established by that
name. G2T does not reinterpret it as Focus, Submit, Enter or a different button.

The experimental TUI export includes the same descriptor in its current visible
operation references, so a thin reader retains it without reproducing the rule.
Backend acceptance, verified effect, public state change and task completion
remain separate. Legacy `observe` v1 operation shape is unchanged.

## Experimental shared Human Reader navigation

`observe_tui_text` renders the actual Human spatial TUI with explicit
`gui2tui.agent.tui-text.experimental.v8` metadata. This is partial viewport
content (`complete_document: false`); the complete current document remains in
the same local response for validation. It is not a lossless model-input mode.
`tui_navigate` publishes `gui2tui.agent.tui-navigation.experimental.v4` receipts.
Legacy `observe`, document v1 and their execution registry remain unchanged.

Version v4 adds `focused.operation_discovery` for the exact current, public,
in-scope focus, even when the layout has clipped that object's binding. Its
`find_action_queries` reuse existing Human public-palette labels and operation
kinds; each `query`/`exact` pair can be passed to `find_action`. No operation ID,
locator or value payload is added. `execution_authority:false` means these hints
are neither executable references nor done evidence. Navigate first, then use
only the newly published `visible_bindings`. Missing/empty hints do not prove
absence elsewhere. Password subtrees, stale bindings and modal-excluded targets
cannot supply a focus or hints; Reader/palette overlays have no base focus.
Older v1-v5 captures retain their original meaning.

Version v5 also publishes `visible_public_sources` for actually drawn read-only
Text/Status sources, and `current_region_public_sources` for the selected Human
region's public roots, including header-only regions. The latter follows Rust
source provenance and removes descendants using the complete ancestor chain;
it does not unfold all region content. Reader/palette overlays suppress covered
base-region references. These are public fact sources, never executable bindings.
The current reader root is likewise a read-only source. Full document nodes may
include a SHA-256 fingerprint of complete public Text, computed from exact UTF-8
bytes; unread, failed or protected content has no digest. This never promotes a
cache preview to complete or proves independent task completion.

Version v6 adds a shared public-source directory to Human F3 and `open_actions`
without a query. Public menu ancestry supplies grouping; all original operations
remain searchable and reachable under their exact public source. Non-Showing menu
sources can be discovered without rewriting their GUI state. Directory rows grant
no execution; entering a source reveals its current operation rows. The renderer's
same current result range supplies `palette.rows` (label, group, source, selected,
can_enter, and execution_authority=false), `path`, `mode`, `can_enter`, and
`can_leave`. Drawn directory sources contribute read-only `visible_public_sources`.

Version v7 adds opaque `entry_ref` values to drawn directory rows. Advertised
`enter_group` accepts a current row's reference to enter it directly, or no
reference to enter the selected row. Rust captures the published exact locator,
parent path and owner before fresh acquisition, then verifies the same ancestry,
session, generation and scope. Reordering cannot rebind a numeric index; missing,
reparented and stale references are rejected. References grant no execution and
are valid only in the observation that published them. `leave_group` returns to
the parent. Neither action accepts query/context/exact, and neither invokes the
Human Enter leaf-execution branch (gui_write=false / activation=not_attempted).

Advertised `next_page` / `previous_page` use the renderer's actual result range;
`has_next_page` / `has_previous_page` describe availability. Human Ctrl+PgDn/PgUp
uses the same result paging method. Plain PgUp/PgDn and scroll_up/down still
scroll details. Human Enter/Right and Left/Esc share directory methods. Typing or
`find_action` searches the original whole public-operation inventory. A missing
path/selection disables selected-row entry until a fresh selection or reopen.
Local reference walkthroughs verify these mechanisms; model discovery and cost
benefits remain unverified.

The advertised `navigation_tools.actions` are mode-dependent. `open_reader`
uses the existing Rust content catalogue, optionally matched by literal
`query` title and public ancestor `context`. Without filters, the current
readable focused root can be used. Multiple matching roots remain ambiguous;
the inventory is not restricted to a primary document. `scroll_down/up` moves
ten wrapped terminal lines in Reader mode, including within one large AX text
block; `next_control/previous_control` moves one line. Human Reader keys use the
same command handler and renderer. `open_outline`, `find_text` and
`choose_content` browse the current content model's headings/search results;
`close_reader` returns to the scene. Tables and virtual collections retain
their existing Human behavior; this extension qualifies text Reader, outline
and search navigation only.

Reader metadata reports root, mode, position, wrapped-line offset, query,
result count/selection, heading count and coverage. The Reader overlay exports
no covered base-scene `visible_bindings` or focused GUI target. Reading a link
or a search result does not invoke it. Explicit control/action search can leave
the Reader, after which only current visible operation references can be used.
All local navigation receipts have `gui_write: false` and
`activation: "not_attempted"`; they confer no operation authority.

Each fresh complete observation reconciles an open Reader against current
scope, source existence and secret exclusion, closes an invalid source and
refreshes available payload. Fresh loaded or unavailable complete-document
text supersedes an older Human range cache even without an AX event. Unknown
coverage remains unknown. Terminal scrolling, selection and folding do not
alter the complete document's facts or execution permissions.

Execution precondition rejection now identifies changed field categories such
as `node.states` or `ancestors` without including source values. The equality
check is unchanged. The client must still observe and decide again after a
`not_attempted` result; an `unknown` result never permits automatic replay.


### Versioned current-publication batch execution

`execute_batch_v1` is an additive experimental command requiring `--spatial-tui`:

```json
{"command":"execute_batch_v1","observation_id":1,"operations":[{"operation_id":"op-1","parameter":"first literal"},{"operation_id":"op-2","parameter":"second literal"}],"width":120,"height":40}
```

The entire1..4 distinct-operation list is validated against the original
unconsumed publication and existing parameter validators before any GUI write.
A rejection consumes the original public observation just like ordinary execute.
Only that frozen candidate list is authorized; it never acquires new targets by
name, ID continuity, order, geometry or locator rebinding. Each original candidate
uses ordinary `agent_execute` fresh preconditions, exact authority and public
backend/readback validation. The publication expiry is not reset per step.

After each attempt G2T captures fresh public state. Changed preconditions,
modal/scope exclusion, rejected delivery, unavailable acceptance or unknown
primitive effect stop the remaining list. Earlier delivered steps are not rolled
back; this is not an atomic transaction. The response includes
`gui2tui.agent.batch.v1`, ordered attempted `items`, `status`, `reason`, and the
latest `observation` / `tui_view`. A post-operation observation failure yields
unknown with no executable current publication. The returned fresh observation,
when available, may be used for a new decision; the consumed original cannot.

Exact `find_action` / `find_command` queries also match a current public node
name independently of role/path decoration. Names are read only for the exact
current locator in the legal non-secret scope. Existing full label/title and
context matching remains; multiple matching operations still report ambiguity.


`open_actions` and `open_commands` also honor a supplied nonempty query by calling
the same literal palette finder (including exact/context/ambiguity). Without a
query they preserve ordinary whole-palette opening. This remains local navigation,
with `gui_write:false` and `activation:not_attempted`; it never dispatches a GUI
operation or limits the complete underlying document inventory.
The literal query, exact mode and context restriction survive palette refresh.
Rendered results and visible operation references use the same current-source
predicate as the navigation result; refreshing does not expand an exact or
context-filtered result into the broader substring list. Multiple matches
remain ambiguous, and an unavailable old locator is not rebound.

### Public read provenance (development source)

Shared document node records add `value_read_status`: `known`, `known_empty`,
`not_requested`, `not_exposed`, `unavailable`, or `redacted`. `value: null` alone
is not evidence of an empty input. The existing `value_complete` field still
separately describes equality with a complete Text payload; a known preview
need not be the whole text.

Choice records add `current_source`. `public_selection` identifies one exact
member returned by the owner's public Selection interface and matched to an
available, scope-checked option. Other values distinguish `public_state`,
`owner_label_match`, `not_reported`, `no_selected_member`,
`multiple_selected_members`, `selection_read_failed`,
`unresolved_public_selection`, and `options_not_exposed`. A public Selection
read does not rewrite cached child state flags or grant execution authority.
Unmatched/multiple members never select the first option by position.

Operation `label_provenance.origin` additionally accepts `public_description` and `content_context`. The latter
marks an untitled content source using explicitly labelled owning-window
context; it does not invent a title on the source node.
The raw name/description remain available, and the Human F3 title and search
reuse the shared label. Description wording does not establish action effects.
These are additive fields; existing v1 command and authority rules are unchanged.

### Public Text default attributes

Current public Text nodes can include `text_default_attributes` with `status`,
`source: "public_atspi_text_default_attributes"`,
`coverage: "object_defaults_only"`, and an `attributes` map. `known` with an
empty map is a successful empty read; `not_requested`, `not_exposed` and
`unavailable` carry null attributes. These are public AT-SPI Text defaults,
not an inventory of all attributes on every character range. Raw keys/values
(for example `wrap-mode`) are preserved without deriving actions or states.
The same source evidence also appears in `document_probes`. Failed metadata
does not hide otherwise supported operations. Secret sources remain excluded.

The thin TUI reader preserves this field for current visible nodes and exact
fresh source readbacks. It is observation evidence, not an automatic task
completion predicate or new execution authority.

Scope selection reconciles providers' per-window remembered Focused flags
against an unambiguous public active surface. Modal and popup precedence is
unchanged. Raw source flags are retained; a HashMap's first Focused object is
not treated as authoritative global GUI focus.

### Shared search and Checked readback

Human command/action search and Agent navigation share Rust literal matching.
Non-exact queries ignore whitespace as well as case; exact queries retain
whitespace. When an ordinary palette query has no literal matches, public rows
sharing query words are shown as **word suggestions**, with their original names
and bindings. Agent navigation reports `status: "suggested"`,
`selection_confirmed: false`, and `match_basis: "shared_query_words"`. Suggestions
are not synonyms or predicted effects; no GUI activation occurs. Exact queries
never fall back to word suggestions. Scope, privacy, locator and current-binding
checks remain in force.

For public action search, a further fallback uses the current public control
description or a whole label word at the start or end of an alphabetic compound
query. The label word must contain at least four characters and leave at least
three characters. These rows report `match_basis: "public_search_hint"`.
The details show the public source and any published description. The normal
viewport publishes current operation references for visible rows.

Nodes additionally expose `checked_state` from public AT-SPI states. A successful
read with Checked present is `known/true`; absent Checked is `known/false` only
for a publicly checkable role or explicit checkable flag. A plain MenuItem
without that support is `not_exposed/null`. `indeterminate`, `unavailable` and
`redacted` never become false. Boundary ancestors expose no Checked truth. Raw
state flags are unchanged. This field is independent of a null text value,
backend acceptance, primitive effect and independent task completion.

### Discovery metadata (TUI view v8 / navigation v4)

`navigation_tools.search_scopes` distinguishes `find_control` (focusable labels in the currently built Human TUI scene) from `find_action` (currently published public operations) and `find_command` (the Human command palette). Query receipts carry `search_coverage`, including space, interaction_scope, literal context filter and exact flag. `not_found` applies to those filters and that space; whole_GUI_coverage is always false. It does not prove missing application capability, complete AX acquisition or absence of future controls.

For each currently drawn public-directory group, `palette.rows[].preview` contains all immediate entries from that same existing Rust directory, entry_count, coverage and execution_authority=false. It has no operation IDs, traversal refs or recursively expanded descendants. Duplicate labels and original order are retained; no goal ranking or silent truncation. Human rows show the direct-entry count and selected Human details expose the same list through normal detail scrolling. Preview labels alone authorize neither execute nor done.

For open_actions/open_commands, context requires a nonempty query; omit both to browse. These literal parameter preconditions are published and checked by the current reader before dispatch. Current operation authority, session/generation/scope/locator/ticket/backend acceptance/readback are unchanged.


### Read-only surface state (TUI view v9)

`scope_surface_public_sources` lists Rust-selected public StatusBar, Toolbar and
Sidebar nodes permitted by the current InteractionScope. Hidden AX surfaces and
sources covered by a TUI overlay may contribute state; they grant no new
`visible_bindings` or operation IDs and do not expand a subtree. Password ancestry,
boundary sources, stale locator matches and modal exclusion remain enforced.

Nodes add `showing_state` with status/value/source/meaning. AX Showing is known
only after an applicable successful public state read; read failures, timeouts,
stale objects, nonapplicability and protection remain explicit. This is not pixel
visibility, occlusion, an action effect, or task completion. Raw states and other
supported capabilities are retained. Existing document consumers may preserve the
additive field; the view/client condition is explicitly versioned for experiments.


### Shared changes viewport (view v10)

`open_changes` opens the same read-only Changes view as Human F8. `scroll_down` and `scroll_up` browse its wrapped lines, and `close_changes` returns to the prior local view. Only currently advertised navigation actions are available. While open, `visible_bindings` is empty. Read changes, return, and discover current operations through the existing action directory before execution.

The Rust runtime compares public facts and advertised operation descriptions at exact locators within the same session/generation and scope. A returning scope uses its previous public inventory. Observation intervals identify historical comparison boundaries. Newly observed does not imply newly created, missing does not imply deleted, and differences do not establish causality or completion. The actual rendered text is common to Human and Agent. Python performs no additional change inference.


### Inline changes (view v11)

The current Human viewport automatically reserves a bottom region for the latest public change summary. `changes.inline_text` is copied from those rendered terminal rows; it introduces no independent semantic selection or execution authority. Structured clients preserve this text too. The panel marks shown/total rows, comparison interval, and clipped long lines. F8/open_changes remains available for the full read-only record. Palette visibility and executable bindings use the reduced control area.


### Current observation and action feedback (view13)

The shared Rust feedback panel includes known current-scope structural surface Showing facts even when unchanged, a dialog observation-scope notice, and current public action labels beside changed sources. These labels are discovery material only; obtain a fresh current operation ID through the existing public navigation before execution. Prior menu-item Showing=false does not itself revoke an advertised action. The reader exports the same rendered inline_text; no Python effect inference is added.

The DeepSeek TUI transport supports explicit thinking configuration through DEEPSEEK_THINKING and DEEPSEEK_REASONING_EFFORT. Default remains disabled. With thinking enabled the CLI uses max_tokens=4096. Research conditions must freeze model, thinking mode, effort and output reservation separately.


### Changed-source inspection (view15 / reader25 / prompt34)

`changes.inspection` carries read-only exact `find_action` navigation plans for changed sources that remain public in the current document and scope. Rust derives the query from the same Human F3 action index; the Changes detail view prints the exact query too. Each entry marks `execution_authority=false` and contains no operation ID. The plan only opens discovery; execution requires a new current published binding and the normal fresh authority checks. Removed, protected, stale and out-of-scope sources cannot supply a current inspection plan. No goal ranking, task-specific synonyms or inferred action effect is added.

Explicit public control names take precedence over shared related group labels in the Human scene. Related labels remain the fallback for unnamed controls. This is presentation policy, not a change to roles, capabilities or TuiDocument organization.


### Local relation memory (view17 / reader27 / prompt36)

The shared Rust runtime retains per-scope TUI region hierarchies, public Action attempts and observation intervals in session-local memory. The default view exports only `changes.memory` counts and the `find_relations` query entry point, not the graph. `navigate/find_relations` requires a nonempty public-name, role or TUI-region query and supports `exact`; context is unsupported. Human F8 then `/` uses the same query and paged renderer. Results are read-only and have no executable bindings; `scroll_down/up` reads further pages and `close_changes` returns. `line_offset`, `line_count` and `more_below` describe the viewport.

Edges describe public containment, observed scope transitions and temporal co-observation; they do not assert causality or task completion. Historical IDs never authorize execution. Currently unavailable or protected sources cannot republish historical labels or values. Scope changes preserve all intervening Action attempts in the comparable observation interval. Backend errors after dispatch retain unknown delivery. Memory resets on session/generation changes and is not cross-process persistent storage. Coverage currently concerns public Action invocation, not every mutation strategy.


### Query-to-action navigation (view18 / reader28 / prompt37)

`open_actions` and `find_action` are advertised from the read-only Changes/Relations viewer and leave that viewer before opening the shared public action palette. Human F3 makes the same transition. This is local navigation, not GUI activation, and removes the need for a separate close call. The resulting current bindings still require an explicit execute request through normal authority checks.


### Historical subview clues and recovery (view20 / reader30 / prompt39)

This supersedes view17's blanket withholding of all historical labels: a separate session-local discovery index may return previously public control labels and named public container/tab ancestors, explicitly marked historical and possibly stale. It excludes text-field contents and values; password-boundary and owner resets retire the index. It does not return historical state or executable IDs. Ordinary unavailable-source effect records still withhold details. Same-scope page changes retain discovery clues; ancestor group names do not prove a particular tab mapping. Current public entrances help rediscover cross-scope content; execution always requires fresh current capabilities.

Human and Agent now share read-only Commands-group enter/leave methods. When advertised, `enter_group` without `entry_ref` enters the selected Commands group; public-source directory rows continue to use current row references. Mode-specific navigation descriptions agree with advertised actions. Neither route executes a GUI operation.

Invalid-plan feedback includes recovery instructions or currently allowed actions. The loop stops after two **consecutive** invalid plans; a valid plan resets this streak, never the request, action, time or cost budgets. Closing/changing a view retires visible execution IDs; rediscover rather than reuse them. This differs from the previous cumulative two-error policy and must be frozen as a new research condition.

Task results explicitly retain `task_verification.status=unknown` with evaluator review pending until independent assessment. Model done remains a stopping decision, not task-success evidence. Independent AX/GUI evaluation is recorded separately, with unknown preserved when evidence is insufficient.


### Explicit reentry after a bounded unknown opening (reader31 / prompt40)

`operation_reentry.v3` may expose a new scope-cycle opportunity after a precisely correlated `accepted=null / effect=unknown` opening receipt: a fresh positive public observation must show a different scope, and a different accepted operation must subsequently return to the exact original public scope. The source/action identity and current capability must still match; the model must choose the current ID with `new_interaction=true`. The eligibility packet preserves the original opening acceptance and origin/away/return observation IDs. It does not change the old receipt, prove causality/task success, automatically replay an operation or relax backend authority. Uncorrelated receipts, missing excursion, read-only return, owner changes and absent current capability do not qualify. Checked-state reentry retains its prior acceptance requirement.


### Current-target contradiction guidance (reader31 / prompt41)

The prompt explicitly asks the planner to compare the requested outcome with the target's latest public facts before choosing done. A related control change does not override a contradictory current surface observation. Missing effect evidence remains uncertain. This is planning guidance only: Rust feedback and operation authority are unchanged, and done still stops immediately without a mandatory verification round. Independent evaluation remains separate. The original excluded diagnostic task is unchanged; no reference action or route is supplied.


### Target-related operation index (view21 / reader31 / prompt41)

The shared Human/Agent relation renderer now leads with each matched target's current known state and public operation candidates whose sources changed in a related observation interval. Each link names its interval and observed source/target changes; temporal association does not establish causality. Session-local attempt counts retain original delivery and available subsequent target observations. No recorded attempt is not proof of never having used the control outside this session. Missing/protected current sources cannot republish old details. Historical IDs never execute; current action discovery and authority remain required. The detailed history remains paginated. This changes Rust presentation only; no model-generated relationships, automatic actions or task-completion predicate is introduced.


### Relation priority without route exclusion (view22 / prompt42)

Related records guide inspection order, never restrict the public operation set. Recorded actions join the candidate index even when their own source state did not change. Deduplicated candidate summaries retain all matching observation intervals in paged details. Historical entrances are rediscovery-only, not assertions of new unexplored routes. Human F3 / Agent open_actions remain available for general discovery. Coverage is session-local and query-relative, not complete GUI function coverage; unavailable/protected details stay withheld. Changes pagination uses full-size offsets instead of a u16 line ceiling.


### Explicit relation-route review (view23 / reader32 / prompt43)

Rust exports `changes.relation_candidates` from the same query that renders the shared view. Fields are current public labels/action names and session attempt counts, never execution authority. While the current relation result has untried candidates, the harness requires exact-label `find_action` inspection, relation scrolling, or a nonempty `relation_skip_reason` to take a different route. Normal `reason` is not a substitute. An inspection is not execution and does not imply success; this is not a mandatory sweep of all candidates. Done/abstain/handoff retain existing stopping policies. Rejections never write GUI and count against the same budgets/invalid-plan policy; decisions and explicit skips are recorded.


### Explicit read-only experience transfer (view28)

After an observation, the local controller may issue `export_relation_experience`
or `import_relation_experience` with a `memory` object. These are not model plan
operations and do not execute GUI actions. The versioned archive retains named
public actions, known checked/showing transitions, observation-interval action
counts, and discovered control labels. It omits text payloads, runtime locators,
operation IDs and tickets. Export currently covers retained records whose source
can still be matched to current public sources; it is not a complete application
behavior model. Previously imported archives are not merged into a new export.

A new session must first observe its own state. Import supplies historical hints
only: current public role/label/action matches gate their presentation, and normal
fresh discovery and execution authority remain necessary. Relationships render
through the shared Human/Agent Changes view. They explicitly state that the
context was reset and temporal association is neither causality nor current
state. All matching intervals remain available through paging. Namespace changes
clear imported memory; a protected text scope also clears it conservatively.
This endpoint accepts an explicitly selected local archive; it does not
implicitly load memory across applications or launch exploration on TUI rebuild.

The research restoration procedure rebuilds a disposable HOME, display and input
fixture, then compares independent public AX state against the pre-exploration
baseline before importing memory. Failed or incomplete comparison blocks the
model run. This is isolated environment restoration, **not** a general GUI undo
or proof of restoration of private/global application state. Neither baseline,
qualification results, nor evaluator screenshots enter model messages. The
condition is prior-exploration-assisted interaction and its exploration cost must
be reported separately from task-time cost.


### State-change-first relation presentation (view29)

Relation queries stably prioritize matched-target state changes over unchanged
observations. Imported intervals show the target before/after values once,
followed immediately by their currently public associated operations. Unchanged
intervals remain in the paginated view; original interval IDs and action counts
are preserved. Candidate summaries carry `observed_state_change`, historical
target observations, interval ID/count, and explicitly unconfirmed causality.
Candidate deduplication keeps the first ranked label/action; full interval
records are not deduplicated away. Session-local interval indexes also rank
matched-target changes first. Human and Agent share the Rust rendering and
ordering; no application-specific rule, new operation, mandatory execution,
model prompt change, or inferred causal binding is introduced.


### Names as hypotheses, observations as evidence (prompt44)

The common Agent prompt distinguishes name-based effect hypotheses, temporal
associations, and fresh observations after execution. A conventional name alone
cannot refute a recorded association with a target change. Finding/inspecting an
action is not a trial of its effect. When an appropriately authorized current
operation is available, the model should consider testing it and reading back
the target, or ground a different route in evidence/constraints. Multi-action
intervals and reset contexts remain uncertain. Unknown delivery is not replay
authorization. No automatic execution or text classifier was added: current
capability/authority checks, other routes and terminal decisions remain intact.
This changes prompt43 to prompt44 only; view29 and reader32 remain unchanged.


### Per-action readback and longer history (view30)

The Rust observation graph now records `single_action_readback` separately from
`historical_interval`. A direct record requires a public pre-action observation,
exactly one newly recorded action, a completed delivery result (accepted/unknown/
rejected retained unchanged), and the first subsequent observation in the same
scope. Scope excursions or multiple actions without intervening observation do
not qualify. Unknown delivery never becomes acceptance or replay permission.

Direct records retain unchanged known surfaces and the action target's known
checked/showing fields: no change in this readback does not prove no delayed
effect. Long baselines remain available for delayed and cross-scope changes;
returning from a dialog does not attribute parent-surface changes solely to Close.
Within changed/unchanged groups, direct evidence ranks ahead of broad intervals.
A first readback is still temporal evidence, not unique causation or task success.

Portable observations retain `evidence_kind` and total action count. Older archives
without the field stay `historical_interval`; they are never promoted. A claimed
single-action record with incompatible action counts is rejected. Import remains
read-only and newly observed current state/authority controls execution. Shared
Human/Agent presentation exposes the evidence type. Reader32/prompt44 are unchanged.
Coverage remains the existing named public Action recording path; this does not
claim complete capture of every application effect or other semantic write kind.


## view34：持久化与增量关系试验

Human/Agent 可用相同的 `--relation-store PATH --relation-context CONTEXT` 显式接入私有单写者档案。便携经验 v3 兼容 v1/v2，合并历史并保存不含执行身份的探索进度；unknown 不自动重放，旧凭据不复用。当前效果扩展与失败边界见 [增量关系档案](incremental-relation-memory.md)。默认不落盘、不主动探索；reader32 / prompt46 不变。

view35 修正增量探索的菜单入口保留：公开 `ShowMenu` 即使已在同一上下文观察过也不跳过，避免菜单未形成新 modal scope 时漏掉发现路径；unknown 仍不自动重放。经验格式仍为 v3，reader32 / prompt46 不变。


### Relation evidence and read-only navigation (view36 / reader33 / prompt47)

Rust supplies `link_kind` on relation candidates. `recorded_action` means the
specific operation occurs in that observation interval (object **and action**
match); `co_observed_operation` means an operation of a related public object,
not an operation recorded as executed in that interval. Interval evidence such
as `single_action_readback` describes the interval, not every candidate's effect.
Neither kind establishes causality or current execution authority. Historical
queries retain their recorded actions and context; discovery paths remain routes,
not effect claims. Human text and Agent metadata share this Rust classification.

Reader relation-review v2 preserves advisory candidates, including old views
without typed links. Only typed recorded-action candidates can require an
execution review. Every protocol-valid `navigate` and `observe` remains allowed,
including `close_changes`, returning and looking up a different action. Terminal
decisions remain immediate. Alternative execution can supply
`relation_skip_reason`; normal current-capability, identity, scope and parameter
validation still applies before this review. This change is locally verified;
previous model results belong to their frozen versions.


### Explicit observation stall counter (reader34; view36 / prompt47 unchanged)

The reader counts unchanged results of consecutive model `observe` plans
separately from the general public-state digest feedback. Two completed,
unchanged explicit observations block a third consecutive observation. A valid
non-observe plan or an actual public-state change resets this explicit counter.
Read-only navigation can leave the GUI unchanged without consuming this allowance.
`observation_progress` publishes `consecutive_unchanged_explicit_observes` and
`explicit_observe_stop_after`; its original all-observation change fields remain
facts rather than a proxy for exploration progress. Duplicate-query checks and
all request, action, time, cost and execution-authority limits remain in force.


### Passive relation memory (view44)

Human and Agent Changes show observed transitions and current actions. There is no offline exploration frontier, scheduling queue or automatic GUI dispatcher. A nonmodal outer dialog still exposes its public controls when focus is in a nested internal window; normal scope and execution checks apply. See [relation persistence](incremental-relation-memory.md).

### Control names and state in the current TUI

Human and Agent use the same control identity. Use an exposed name or public label relation when available. A structurally identified editor may use its owner's name and role. An unnamed input can be identified by role and the current observation's node number. An editable value or range reading belongs beside that identity. Operation IDs remain scoped to their publication.

| Question | Compact presentation |
| --- | --- |
| Which control? | Public name and role, or an unnamed role such as `Unnamed TextInput #1631`. |
| What can I do? | The advertised action beside the target. |
| What is its state? | A relevant property such as `value="A1"`, `checked=true` or a numeric value. Known empty text is `value=""`. A shortened text or cache-only excerpt is marked `preview`. |
| Where is it? | Public owning area such as `Formula Tool Bar`. Showing describes the source's own AX state. |

The compact row keeps the facts needed for the current choice. Public operation details, provenance and text reads remain available through the existing views. A role or an area's name alone does not establish what an action will commit.
