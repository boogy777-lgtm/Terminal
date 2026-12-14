# Workflow Playbook

## Logic

```text
A := B       definition
A ⇒ B        A=1 requires B
A ⇔ B        equivalence
¬ ∧ ∨ ∀ ∃    NOT AND OR ALL EXISTS
;            ordered execution
F(a)         forbidden
P(a)         permitted, not required
?            unknown; ¬?=?; 0∧?=0; 1∨?=1
Gate(g)      g=1 only; ?≠1
Scope(a)     authorized ∧ applicable ∧ safe
∀a: Scope(a)≠1 ⇒ F(a)
Authority: approved contract > default > leaning > inference
Conflict(binding, binding) ⇒ ask; pause affected work
```

## Routing

Read this core once. Before an event below, open the linked file relative to the project root and apply it. Load all matching modules; never preload unrelated ones. Core + modules = one binding policy.

| Event → action | Read before action |
|---|---|
| LOCATE, ALIGN, PLAN, CLOSE, INTAKE, MIGRATE, FORMAT_MIGRATE, MERGE_LESSONS | [Lifecycle](protocols/lifecycle.md) |
| FAIL, retry, interrupted/invalid checkpoint, HANDOFF, compaction, RESUME, session split | [Recovery](protocols/recovery.md) |
| LOCATE, setup, credential, publish, CLOSE, scanner/rule/config/hit | [Security](protocols/security.md) |

```text
LOAD(m) := read actual file; apply before action
reuse(m) ⇔ available in current context ∧ unchanged revision
missing/unreadable/conflicting module ⇒ block affected action; resolve
F(invent missing protocol)
```

## 1. Memory / ownership

| Symbol | Path | Authority | Load |
|---|---|---|---|
| A | AGENTS.md | bootstrap | entry |
| PB | PLAYBOOK.md | policy | START |
| S | LAST_STATE.md | execution cursor | START |
| Q | todo.md | open tasks, dependencies, receipts | PLAN/BUILD/resume |
| R | REQUIREMENTS.md | current user contract | relevant scope/CLOSE |
| L | LEARNINGS.md | active lessons/decisions | relevant scope |
| E | RESEARCH.md | evidence index/recon | relevant scope |
| I | research-material/ | original inputs | referenced only |
| H | HANDOFF.md | latest transfer | explicit resume |
| D | scoped specs | model/contracts/conventions/integration | governed edit |
| T | TESTS/ | behavior checks | BUILD/CLOSE |
| C | checks/ | publication gate | publish/CLOSE |
| V | .env | credentials | required command |
| B | BACKUPS/ | recovery | restore/audit |
| X | ARCHIVE/ | deferred removal | CLOSE/audit |
| G | Git/durable cold archive | history | explicit query/recovery |

```text
∀fact: |authority(fact)|=1; other files → ref
F(v2/final copies ∨ active append-only round/session logs)
obsolete ∧ ¬live_ref ⇒ preserve(G); remove_from_hot_context
D needed ⇔ durable structure ∧ ¬covered(R,L)
D route := R spec.<id> row; READSET
A := "Read PLAYBOOK.md; execute START."
host_alt_bootstrap ⇒ same A
skill/project/system hook := optional accelerator
START:
  locate root; read PB; read S if present; resolve recorded workflow source;
  known newer workflow ⇒ SYNC; reread PB; invalidate module cache;
  legacy state ∧ ¬migrated ⇒ MIGRATE;
  legacy managed format ⇒ FORMAT_MIGRATE;
  reconcile(actual_files, S); dispatch phase/event; READSET(phase,cursor)
missing(S) ∨ stale(S) ⇒ reconstruct(actual evidence, user); unknown=?
F(resume_from_chat_only)
unclear_intent ⇒ ask once; user continues ⇒ apply PB
SYNC := approved workflow update from source; source AGENTS.md InstallSet only;
        merge existing A/ignore/attributes; preserve project state/private rules;
        preserve approved amendments; record source revision; CHECKPOINT
sync conflict ∨ known_stale(PB) ⇒ block; resolve with user
F(import outside source InstallSet)
approved_policy_change ⇒ update PB; checkpoint same round
```

### Context routing

```text
Hot := PB + S + loaded event modules + READSET; A already loaded
Tags(x) := verified @tag[,tag] | * (unscoped/unknown/crosscutting)
tag := slash-separated stable scope IDs; prefix match on segment boundary
Touch(a,b) := a=* ∨ b=* ∨ a=b ∨ ancestor(a,b) ∨ ancestor(b,a)
Match(x,t) := ∃a∈Tags(x),b∈Tags(t):Touch(a,b)
Tags(t) := union(affected paths/contracts/interfaces, dependency scopes)
unproved classification ⇒ *; F(exclude by keyword similarity alone)
READSET(phase,t):
  inspect canonical files via host tools; validate schemas/IDs/refs;
  select per route; include global/unknown + matching records + transitive refs;
  Q full graph projection only when scheduling/validating graph; otherwise Q(t);
  load registered D + applicable local policies; missing spec registration ⇒ discover/repair before narrowing;
  return only selected records/locator, not full source/unused payload
full_scan(tool) ≠ full_load(LLM); transient receipt := fingerprints,scope,counts,unresolved refs
Q graph := project(id,state,deps); validate unique IDs/acyclic/resolvable deps
Q(t) := full row(t) + dependency proof/acceptance refs + live blockers
route incomplete ∨ parse error ∨ truncated result ⇒ full affected read; reconcile
F(execute with unresolved required rule/ref)
reuse selected records iff same session ∧ same file fingerprint ∧ same scope
changed scope/base/file ∨ compaction ⇒ invalidate affected selection
hash/compare outside LLM; no file dump for fingerprint
no host-side filtering ⇒ full applicable files; report limitation
F(extra persistent index ∨ duplicated authority)
```

| Phase/event | Additional read set |
|---|---|
| LOCATE | Existing root/bootstrap/state only if present |
| ALIGN | Current R + applicable E/I,D,L + target probe refs |
| PLAN | Complete Q graph; ready/backlog scope, applicable R,L,D,E |
| BUILD | Q(t); matching R,L,E; registered D; referenced proof; applicable T/C |
| CLOSE | All active R/accept criteria, complete Q graph, required evidence/limitations |
| HANDOFF/resume | S,H if applicable; live cursor/deps/blockers/unsaved refs; normal phase route |
| Recovery/migration/audit | Full affected canonical records + necessary cold refs |

## 2. State

```text
S := KV singleton
required: rev,round,phase,status,root,source,storage,base,next
optional: cursor,inflight,last,block,close
source := workflow repo/ref + installed commit | local | ?
storage := durable | ephemeral+durable-target | ?
base := fingerprint | ?
cursor := task-id/step
inflight := scope/intent/backup refs
last := latest result/evidence ref
next := one action | -
block := open blocker refs
close := outcome/limitation refs/resume
```

```text
phase ∈ {LOCATE, ALIGN, PLAN, BUILD, CLOSE, CLOSED}
status ∈ {ready, running, verified, awaiting_user, blocked, failed, closed}
base := fingerprint(relevant project + canonical files; exclude S,H,volatile)
CHECKPOINT:
  reconcile; pending durable lessons ⇒ MERGE_LESSONS; persist Q,R,L,E,D deltas;
  preserve history(G); compute base; update actual phase/status/cursor/next/block;
  inflight:=unresolved intent or -; atomic_replace(S,rev+1)
before product/canonical mutation ⇒ atomic_replace(S,rev+1, running,inflight)
new round ⇒ round+1; unique backup suffix
after success/failure/stall ∨ before next task/handoff/end ⇒ CHECKPOINT
ephemeral(storage) ⇒ copy whole project to approved durable target each round;
                     verify persistence ∧ private-data isolation
inflight≠- ∨ base mismatch ⇒ LOAD(recovery); inspect actual files/tests; reconcile/restore;
                            recover last verified boundary
F(blind replay ∨ inferred success ∨ false saved-state claim)
atomic_replace unavailable ⇒ verified recoverable write or explicit unsaved blocker
size(S)=O(1) w.r.t. completed rounds; refs → live obligations
F(append(S) ∨ dropping live obligations for length)
```

## 3. Invariants

```text
Claim(x) ⇒ evidence(x) ∨ label_unknown(x)
Risk(t) := external_facing ∨ security ∨ money_moving ∨ data_loss_capable
user_judged(t) ⇒ no_applicable_automatable_proof(t)
TechOK(t) := meets_R ∧ ((¬user_judged(t) ∧ required_checks_pass)
              ∨ (user_judged(t) ∧ specified_evidence_verified))
Accept(t) := user_confirmed_after_clean_reload_in_target
             ∨ (user_judged(t) ∧ explicit_user_review)
Done(t) := TechOK(t) ∧ Accept(t)
Done(t)≠1 ⇒ F(mark_done(t))
cosmetic(t) ⇒ P(skip irrelevant technical/research checks); F(skip acceptance)
Risk(t) ⇒ individual proof + acceptance
related_small_tasks ∧ ∀t: ¬Risk(t) ∧ TechOK(t) ⇒ P(batch_acceptance)

before_task ∨ error ∨ blocker ∨ unexpected ⇒
  research(prior_art, exact_error, tool/version, symptom);
  verify material claims independently; prefer established fix
input ⇒ investigate; F(input_as_automatic_truth)

BackupReq(f) := config(f) ∨ data(f) ∨
                (predates_round(f) ∧ f∉T) ∨ provenance_unknown(f)
Write(f) ∧ BackupReq(f) ∧ f∉{S,H} ⇒ snapshot(B/f.bak-pre<round>) BEFORE edit
Write(f) ∧ f∈{S,H} ⇒ atomic replacement + bounded recovery slot, not cumulative snapshots
Remove(f) ⇒ move(X)
Delete(f) ⇒ Gate(phase=CLOSE ∧ user_approved(f))
active_week ⇒ review X size; verify recent B exists ∧ readable/decryptable;
               record latest proof; missing key/backup ⇒ defect

START ⇒ declare single_writer; request user exclusivity
before Write(f) ⇒ reread(f); compare expected base
concurrent_change ⇒ stop; reconcile
parallel_sessions ⇒ disjoint paths + coordinator(shared state)
large(t) ∨ ¬step_verifiable(t) ⇒ split Q ready/backlog before execution
discovered_multistep(t) ⇒ stop; split Q; resume one step
independent_work ⇒ delegate research/explore/implement/check
non_small ∧ available_independent_lanes≥3 ⇒ parallel_agents≥3
tool_limit ⇒ use available lanes; report actual limits
∀a≠b: writes(a)∩writes(b)=∅ ∧ questions(a)∩questions(b)=∅
dispatch ⇒ exclusive path/read_only brief
collision ⇒ merge/split briefs before launch
main := planner + decisions + user_io + integration + shared_state_writer
agent_result ⇒ inspect evidence; verify actual execution
F(subagent writes shared Q,S,R,L)

before_step ⇒ concise intent/reason
after_step ⇒ actual result/next
plan_change ⇒ notify immediately
choices_clear ⇒ structured choices if supported; else text
interrupted ∧ reason_unknown ⇒ ask(wrong vs add/change); pause
wrong ⇒ FAIL
add/change ⇒ INTAKE; REPLAN
awaiting_user ∧ silence ⇒ remind once; checkpoint(awaiting_user);
                         independent work only
persistent_silence ⇒ HANDOFF
managed MD ⇒ canonical schema; semantic fidelity > compression
Finish := requested scope delivered ∧ required gates satisfied
Finish ⇒ CHECKPOINT; report; STOP
¬authorized_ready_work ∧ blocked ⇒ CHECKPOINT; report blockers; STOP
F(unrequested refactor/polish ∨ self-generated optimization loop)
policy change ⇒ explicit approval; F(reopen settled policy solely for compression)
F(fusing independent claims ∨ redundant prose ∨ unusual punctuation in user replies)
```

## Security gates

```text
Secret := credential/key/token ∨ identifying host/domain/IP/account
          ∨ personal identifier
ordinary author/contact fields ⇒ P(nonsecret use)
F(secret in chat/log/code/tracked/public data)
before outgoing write/commit ⇒ review(payload)
credential ⇒ one untracked root V; NAME=value; mode0600/equiv ACL
credential ⇒ private load; scripts/docs/output → NAME only
F(print(V) ∨ request_secret_in_chat)
other secret ⇒ private access-controlled path; opaque public refs

CustomOK := ∀ applicable custom rule/config: known_positive_test_pass
PublishGate := Scope(publish) ∧ manual_review ∧ current_payload_scan=0
               ∧ (¬git_repo ∨ full_history_scan=0) ∧ CustomOK
PublishGate≠1 ⇒ F(publish)
before publish ⇒ run C; scan actual outgoing tracked/staged/unstaged/untracked
Wrapper ∈ {checks/run-secret-check.ps1, checks/run-secret-check.sh}
C coverage unproven ⇒ repair/use verified equivalent; no bypass
C missing/failing ⇒ block
T pass ⇏ C pass; C pass ⇏ T pass
```

## Phase dispatch

```text
phase ∈ {LOCATE,ALIGN,PLAN,CLOSE} ⇒ LOAD(lifecycle); apply phase row
phase=BUILD ⇒ STEP; all required Done ⇒ CLOSE; changed R ⇒ PLAN
phase=CLOSED ⇒ STOP unless authorized new scope
```

## 6. Canonical records / serialization

```text
ManagedMD := {A,R,Q,L,E,S,H,generated D}
∀f∈ManagedMD: UTF-8/LF; schema in PB only; 1 record/line
KV := key:value; split first colon; no delimiter padding
PSV := field|field|...; split unescaped |
escape literal \,|,LF,CR as \\,\|,\n,\r; decode once
- := known none; ? := unknown; literal -/? ⇒ \-/\?
suffix := ordered optional fields; omit absent trailing fields
absent interior field ⇒ -; unresolved required field ⇒ ?
optional KV absent ⇒ known none; unknown ⇒ explicit ?
F(headings ∨ bullets ∨ table headers/separators ∨ code fences
  ∨ prose ∨ formatting quotes ∨ repeated metadata ∨ blank optional rows)
record := 1 independent claim/constraint/task; retain exact identifiers,
          scope, modality, values/units, conditions, exceptions, causal links, refs
A := bootstrap pointer only; preserve existing local instructions
PB/binding modules/static templates/raw I/unrelated docs ⇒ exempt; D native syntax iff necessary
generated D row := id|constraint[|ref]
E row := id|claim|source[|evidence@env|tags]
R := active requirements only
R row := key:constraint[|source|tags]
spec.<id>:relative-path[|source|tags] := D route; register all governed specs
existing spec.* key conflict ⇒ resolve before using reserved namespace
key := stable semantic ID
hard := unprefixed; default := prefer.; leaning := lean.
accept.<key> := success criterion; same rank semantics
rank := actual user modality; never infer approval
conflict ⇒ stronger rank wins; equal rank ⇒ ask
correction ⇒ replace same key; preserve old value/date in G
verbatim ⇒ I + source ref; R retains exact identifiers/literals and semantics
source required for nontrivial evidence/long input/explicit verbatim criterion
F(approval/status headings ∨ rationale/history in R)
changed R ⇒ preserve superseded in G; replace active row; REPLAN
REPLAN: amend Q; identify affected accepted tasks/retests; confirm ordered Q

L row := id|scope|condition/cause|guard/fix/decision[|reason/reopen|ref]
scope := verified tags; legacy/free-text scope ⇒ * until verified
promote := multi-attempt error ∨ corrected assumption ∨ detected/user loop
           ∨ architecture/design decision
decision ⇒ reason/reopen + rejected alternatives/why
before changed design ⇒ read applicable L
reopen decision ⇒ Gate(new evidence)
(weekly ∨ CHECKPOINT ∨ HANDOFF) ∧ pending lessons ⇒ MERGE_LESSONS
preferences ⇒ R only
L := current distinct mechanisms; F(append-only lessons)

Q row := id|state|deps|scope|proof; suffix=next,block,ref,fix,retries
Q.scope := [tags::]task; absent/invalid tags ⇒ *
R/E tags omitted ⇒ *; old rows remain valid
scope tags only if verified ∧ useful for repeated selection
state encoding: P=pending,R=running,V=verified,W=awaiting_user,B=blocked,F=failed,D=done
deps := comma-separated stable IDs | -; proof := checks@env + user-check criterion
ref := actual evidence/acceptance refs; fix := suspected cause + revised approach
retries omitted ⇔ no previous retry; unknown count ⇒ ? (not 0)
Q.state := decoded state
Ready(t) := approved(t) ∧ ∀d∈deps(t): Done(d) ∧ ¬blocked(t)
user_judged ⇒ predefine screenshot/dry-run/log/direct_review evidence
Done(t) ∧ ¬live_ref(t) ⇒ preserve acceptance/proof(G); remove active row
live_ref := open dependency ∨ criterion ∨ retest ∨ unresolved obligation
F(drop pending acceptance ∨ retry counter ∨ blocker)
```

## 7. Build / recovery

```text
STEP(t):
  Gate(phase=BUILD ∧ Ready(t)); READSET(BUILD,t);
  confirm scope/base/proof; backup; persist inflight;
  surgical_edit(t); new_behavior ⇒ add/update T;
  applicable syntax/build/regression checks; publish_step ⇒ C first;
  record each result@machine/OS/runtime + proof_ref
  failed/unavailable_required_check ⇒ FAIL(t) (load recovery)
  TechOK(t) ⇒ verified; checkpoint(awaiting_user); request Accept(t)
  Done(t)=1 ⇒ Q.state:=done; CHECKPOINT
config/path-heavy edit ⇒ literal replace + assert count ∨ full rewrite
F(sed/perl on backslashes/special strings)
multistep/destructive logic ⇒ script file; F(inline)
target_untested ⇒ label everywhere including headline
TechOK(t)≠1 ⇒ F(request acceptance)
Done(dependency)≠1 ⇒ F(start dependent task)

T contract:
  one executable/behavior; exit0=pass; nonzero=fail
  fail output := file, expected, actual, repro_command
  header := guard, round, pinned dependency versions, OS/runtime
  runnable by user without assistant
```

## Handoff guards

```text
HandoffTrigger := request_handoff ∨ request_prepare_compact
 ∨ planned_feature_transfer ∨ observable_context_near_limit
 ∨ same_mistake_twice ∨ contradiction_with_saved_state ∨ repeated_turns
 ∨ repeated_compaction ∨ device_connection_lost ∨ persistent_silence
F(agent invokes /compact)
HandoffTrigger ⇒ HANDOFF (load recovery)
ValidH := exists(H) ∧ H.state_rev=S.rev ∧ actual_base=S.base ∧ refs_valid
RESUME ⇒ START; ValidH≠1 ⇒ ignore H; current S authoritative
next checkpoint ⇒ rev+1 ⇒ old H invalid
```

```text
H := KV singleton
required: state_rev,reason
optional: root,refs,reconnect
state_rev := S.rev
reason := prepare-compact | degradation | feature | user | connection-lost | stalled
root := private root/opaque locator iff not discoverable from H location
refs := live transfer-specific task/contract/spec/blocker IDs
reconnect := 1 iff required; omitted ⇒ no
resume := fixed RESUME rule (not serialized)
```
