# Threat models

STRIDE models of the parts of Tern that cross a trust boundary in
[architecture §Security](../architecture.md#security-binding). One file per
component, `NNNN-<component>.md`, from the `create-threat-model` skill's
template; numbers are never reused. Threat IDs (`TM-<component>-nn`) stay
stable so tasks and bugs can cite them.

## Priority list

1. **SSH askpass and stored credentials** (spec 0006, §Security 3):
   secrets cross a local socket and the OS keychain. Done: 0001.
2. **Escape sequences from programs and remote hosts** (§Security 1):
   titles, OSC 8 links and OSC 52 clipboard writes, before T-002 honors
   any of them. Done: 0002.
3. **Plugins** (spec 0016): a program the user enabled sends actions that
   reach terminals and the UI. Done: 0005.
4. **Port forwarding** (spec 0017): listening sockets on this machine and
   the server that carry the user's SSH access. Done: 0004.
5. **Plugin registries** (spec 0024): code downloaded from a site and
   unpacked into the plugins folder. Done: 0006.

## Register

| Model | Component | Date | Status |
|---|---|---|---|
| [0001](0001-ssh-askpass.md) | SSH askpass and stored credentials | 2026-11-04 | accepted; residual risks signed off in OQ-016 |
| [0002](0002-escape-sequences.md) | Escape sequences from programs and remote hosts | 2026-11-05 | draft; residual risks await sign-off in OQ-017 |
| [0003](0003-sftp.md) | SFTP sidebar: remote names, edit copies, opening, uploads | 2026-11-06 | accepted; residual risks signed off in OQ-023 |
| [0004](0004-port-forwarding.md) | Port forwarding: listening sockets, forward processes | 2026-11-11 | draft; residual risks await sign-off in OQ-034 |
| [0005](0005-plugins.md) | Plugins: the Tern ↔ plugin process boundary, confirmed terminal actions | 2026-11-12 | draft; residual risks and the process-tree kill await the owner in OQ-035 |
| [0006](0006-plugin-registries.md) | Plugin registries: indexes, signed zips, unpacking, registry keys | 2026-12-02 | accepted; residual risks signed off in OQ-045 and OQ-046 |
