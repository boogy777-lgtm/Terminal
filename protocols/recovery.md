# Failure / handoff

```text
FAIL(t,fix):
  Q.state:=blocked/failed
  corruption ⇒ restore(B)
  logic_failure ⇒ surgical revert
  preserve error/attempt evidence same day; CHECKPOINT
  diagnose(error,reproduce,delta); research prior fixes
RetryOK(fix) := retries(fix)<2 ∧ suspected_cause_recorded
                ∧ revised_approach_addresses_cause ∧ ¬HandoffTrigger
RetryOK=1 ⇒ persist retries+1 BEFORE attempt; retry
RetryOK≠1 ⇒ stop; escalate cause/evidence/options (HANDOFF if triggered)
F(reset retries on new session ∨ relabel same fix to evade limit)
```

```text
HANDOFF:
  stop new tasks; reconcile; CHECKPOINT;
  atomic_replace(H, KV(S.rev,reason,root if required,reconnect if required,transfer refs));
  verify actual S/base/refs; stop expansion; return short resume instruction
auto_compaction_once ∧ ¬HandoffTrigger ⇒ stop; CHECKPOINT; START;
                                        resume last verified boundary
context_near_limit ⇒ HANDOFF before host compaction when observable
P(user/host compaction after handoff)
F(guessed token count as fact ∨ append(H) ∨ duplicate canonical records)
large_feature_build ⇒ P(one chat/feature); small ⇒ single chat unless trigger
```

```text
new HANDOFF ⇒ regenerate from canonical files, not old H
transfer constraint ⇒ persist in authority before H
connection_lost ⇒ stop retries; reconnect before work
file_access/write unavailable ⇒ F(claim_saved);
  output paste-ready fallback(root,last_verified_rev/cursor/refs,unsaved,unknown,reconnect)
access restored ⇒ reconcile; HANDOFF if still needed
F(ask user to repeat already recorded facts)
```
