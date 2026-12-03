---
status: now
blocked-by: []
---
# T-121: Threat model for plugin registries

Write threat model 0006 (STRIDE) for spec 0024 before it is approved: the
registry ↔ Tern boundary (a hostile or taken-over registry, a tampered
index or zip, zip paths and zip bombs, a second registry pushing an update
into another registry's plugin, text in an index, what a request tells
the host). Its mitigations go into spec 0024, its residual risks to the
owner as an open question, and it decides whether signed indexes move from
*Later* into scope. Add it to `spec/threat-model/README.md`. Area: meta.

Spec: ../spec/0024-plugin-registries.md

**Done (2026-12-02):** `spec/threat-model/0006-plugin-registries.md`,
TM-reg-01 to -20. Its mitigations are in spec 0024. The owner asked for
signed zips while it was written, which settled the signing question and
TM-reg-16. Residual risks, the signing key's home and the crate for the
check are OQ-045.
