# Secret checker

```text
PublishGate := manual_review ∧ current_payload_scan=0
               ∧ (¬git_repo ∨ full_history_scan=0) ∧ CustomOK
PublishGate≠1 ⇒ F(publish)
T pass ⇏ C pass; C pass ⇏ T pass
```

## Commands

```powershell
.\run-secret-check.ps1 -Target C:\path\to\repo
```

```sh
./run-secret-check.sh /path/to/repo
```

## Coverage / config

```text
legacy_wrapper(git_repo) ⇒ betterleaks git
legacy_wrapper(¬git_repo) ⇒ betterleaks dir
git-only pass ⇏ current payload pass
required coverage := outgoing bytes (staged,unstaged,untracked candidates)
                     ∧ (git_repo ⇒ full history)
missing coverage ⇒ block; verify CLI; repair/use equivalent scanner
known-positive cases := history-only,worktree-only,untracked-only,
                        merge-only(if applicable),private-rule,offline
scan/log ⇒ redact secrets; exclude nonpublishing private inputs as appropriate
missing scanner ⇒ install stable (winget/brew/release)
outdated ⇒ update stable
offline ∧ installed ⇒ warn; scan installed
offline ∧ missing ⇒ block
F(commit binary)
config := merge(builtins,betterleaks-extra.toml,scan-private.toml?)
[extend] useDefault=true
F(stack --config flags)
shared patterns → betterleaks-extra.toml
actual private identifiers → ignored/private scan-private.toml
∀protected identifier: narrow rule
credentials → untracked root .env; NAME=value; mode0600/equiv ACL
F(real credential in config/chat/log/docs)
change(rule/config/merge) ⇒ scratch known-positive scan
¬expected_hit ⇒ broken config; block; fix
key=value gaps := [ \t]* / [ \t]+; F(\s gaps)
hit ⇒ review/redact; rotate exposed credential; authorized cleanup(file,history); rescan
exit0 := no detected hits; exit0 ⇏ absence of secrets
```
