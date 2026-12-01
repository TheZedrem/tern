---
status: later
blocked-by: []
type: bug
---

# T-118: The settings' YAML editor rewrites the key line of an unindented block list

Found while testing T-117. For a block list whose items aren't indented,

```yaml
clipboard_programs:
- sofka
```

`yaml::set_list` (and presumably `set_scalar`, through the same `span()`) returns `clipboard_programs: [vim]` followed by the old `- sofka` line instead of `None`. `span()` in `src/settings/yaml.rs` counts only deeper lines as part of an entry, and YAML allows a list's items at the key's own indent.

Nothing corrupt is written today: `Change::edited` reads the result back, sees it no longer parses as asked, and refuses with the usual notice (pinned by `a_clipboard_programs_list_over_several_lines_is_refused_not_corrupted`). The helper itself should refuse.

Spec: ../spec/0009-settings-screen.md (in-place edits).

**Definition of Done:**
- `span()` takes `- ` lines at the key's indent as part of the entry
- `set_scalar` and `set_list` return `None` for such a list, with a yaml-level test
