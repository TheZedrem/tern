---
status: approved     # draft | approved | implemented
phase: 5
tasks: [T-129]
related: [spec 0016, spec 0018, spec 0019, spec 0020, spec 0024, OQ-047]
---

# Spec: Kubernetes plugin

Pins what the optional Kubernetes plugin shows and runs: the pods of one
context and namespace in the sidebar, with a shell, logs, describe and
YAML for a pod, each in a terminal split. It is a plugin of the official
registry and uses spec 0016's protocol as it is; Tern's code doesn't
change. The owner's answers to its choices are in OQ-047.

## Problem & goal

Getting into a pod means typing its generated name
(`web-7d4b9c6f5-x2x8q`), its namespace and often a context, again for
every `exec`, `logs` and `describe`.

Done means: with the panel open, the user picks a pod and gets a shell or
its logs in a split with two clicks, on the cluster and namespace the
panel names, without typing any of them.

## Scope

**In scope:**

- A sidebar panel for the clusters in this machine's kubeconfig, whatever the active pane is
- Choosing a context and a namespace in the panel; a filter over the pod list
- Per pod: a summary, Shell, Follow logs, Describe and YAML, per container where that applies

**Out of scope:**

- Anything that changes the cluster (delete, restart, scale, apply, edit): a later decision, as lifecycle controls are for Docker (spec 0019)
- Other resources as lists (Deployments, Services, Nodes, …) and Secrets in any form: *Later*
- Port forwards to a pod: with plugin port forwards (spec 0016, `request_portforward`)
- Watching the cluster: never without a Refresh; no polling
- The clusters an SSH pane's host can reach ("remote detection"): considered, not committed (architecture §Roadmap, Considered; owner, 2026-12-03)
- Choosing a kubeconfig file, or reading a pane's own `KUBECONFIG`: *Later*, with plugin settings if asked for

## Design

### Affected areas

- `plugins/kubernetes/` in the registry repository `TheZedrem/tern-plugins` (`plugin.yaml`, `main.py` with its `main.py.lock`, `kubernetes.svg`, `README.md`), its tests in that repository's `tests/`
- Tern: `README.md` and `spec/architecture.md` §Roadmap name the plugin. No code

### Model

- **Run by `uv`, with its requirements in the script** (owner,
  2026-12-03). `run` is `uv run --script main.py`; `main.py` names its
  Python version and packages inline (PEP 723), and `main.py.lock` pins
  every package with its hash. So the plugin needs `uv` on `PATH`,
  nothing is built for the registry, and it uses the official
  `kubernetes` client for the kubeconfig, the login and the requests
  instead of its own code. The first start downloads the packages from
  PyPI; later starts use `uv`'s cache.
- **This machine's kubeconfig, for every pane [load-bearing].** The
  panel shows the clusters of the kubeconfig Tern's environment names
  (`KUBECONFIG`, else `~/.kube/config`), also while an SSH pane has the
  focus. `follow_pane` and the `pane_info` right are there only because
  a split button is bound to the active terminal (spec 0016): the plugin
  redraws for each pane and ignores what machine it is.
- **`kubectl` only in a split.** The plugin lists through the cluster's
  API. `kubectl` from `PATH` is what a command button runs, so the user
  reads and gets the command they know.
- **Context and namespace are always explicit [load-bearing].** The panel
  starts on the kubeconfig's current context and that context's
  namespace, else `default`. From then on every request goes to the
  shown context and namespace, and every command on a button carries
  `--context=<name>` and `--namespace=<name>`. So `kubectl config use-context` in a terminal
  can't move a command the panel already shows, and the header names
  what a click will reach.
- **The plugin never writes a kubeconfig [load-bearing].** Choosing a
  context in the panel changes the panel only, and a token the client
  renews is not written back. The choice lives in the plugin's memory
  until its process ends.
- **Read-only [load-bearing].** The plugin itself sends only `GET`
  requests: the namespaces, a namespace's pods, one pod. `kubectl exec`,
  `logs`, `describe` and `get -o yaml` run only in a split the
  user opened with a click on the button that shows the command
  (`open_split` with `confirm_on_click`, spec 0020).
- **Names are untrusted [load-bearing].** Pod, container and namespace
  names must be valid Kubernetes names (lowercase letters, digits, `-`,
  `.`; at most 253 bytes) or the entry is shown without actions. A
  context name is any text a kubeconfig holds, so it is passed only as
  the value of `--context=`, never as an argument of its own, and one
  with a control or format character can't be chosen. The shell's
  executable stands after `--`.
- **Queries are remembered until Refresh.** A result is kept in memory
  per context and namespace. Switching panes redraws from it and asks
  nothing; Refresh, a new context or namespace, or closing and opening
  the panel asks again. A query that takes over 12 s is given up with a
  message.
- **The pod list is kubectl's own table.** Name, ready count, status,
  restarts and age are the columns the cluster computes for
  `kubectl get pods` (the API's table format), so the
  status is the one the user knows (`CrashLoopBackOff`, not a phase). At
  most 200 pods are shown, with a line saying how many there are; the
  filter field narrows the list by a part of the name, before the cut.

### Flows

1. **Open the panel:** "Loading…", then a header row with the context
   and namespace, the buttons Context, Namespace and Refresh, the filter
   field and the pods. Without `pane_info` or a terminal: a line saying
   what to enable. No kubeconfig, or a cluster that fails or doesn't
   answer in time: the error, cut at 500 characters, and Refresh. No
   current context: the context list.
2. **Context:** lists the kubeconfig's contexts with their cluster; a
   click shows that context's pods in its own namespace.
3. **Namespace:** lists the namespaces; a click shows its pods. When the
   list is forbidden or fails, the reason is shown and the input field
   takes a namespace's name.
4. **Select a pod:** status, node, pod IP, start time and each
   container's image, state and restarts, then Shell, Follow logs,
   Describe and YAML. A pod that is gone by then says so.
5. **Shell or Follow logs:** a preview with the whole command on its
   button. A pod with several containers lists them as rows; the one
   named by the `kubectl.kubernetes.io/default-container` annotation,
   else the first, is chosen until the user clicks another. Shell runs
   `/bin/sh` (`cmd.exe` for a Windows pod) and takes another executable
   from the input field. Follow logs shows the last 100 lines and
   follows. One click on the command button opens the split; Back
   returns.
6. **Describe or YAML:** the same preview, for the pod. YAML's preview
   says the output includes the environment variables written in the
   pod's spec.
7. **The active pane changed before the click:** Tern refuses the
   stale button by its revision (spec 0016); the plugin has redrawn the
   same view for the new pane by then.

### Startup impact

Nothing. The plugin starts when its panel is first shown, and asks a
cluster only then.

### Platform notes

- Windows 11 and Linux: `uv` and `kubectl` from `PATH` (Docker Desktop
  ships a `kubectl.exe`). The manifest's `run` is the same on every OS.
- A WSL pane is a pane like any other: the panel shows Windows'
  kubeconfig, and its splits run Windows' `kubectl`.
- Without `uv` the plugin doesn't start, and Tern shows spec 0016's
  failed-spawn notice. Without `kubectl` the lists work and a split
  reports the missing program.
- A kubeconfig that logs in through a helper (`aws`, `gke-gcloud-auth-plugin`,
  `kubelogin`) runs that helper with each query. The helper gets an
  empty stdin, never the plugin's event stream; one that waits for a
  browser or a prompt ends in the 12 s timeout. Logging in once in a
  terminal fixes it.

### Security & privacy

- **Stored:** nothing. Pod lists, the chosen context and namespace live
  in the plugin's memory. The client reads the kubeconfig's keys and
  tokens to log in; the plugin shows, logs and keeps none of them.
  `uv` keeps the downloaded packages in its own cache.
- **Network:** opening the panel contacts the cluster of the shown
  context: the user's act, as with the Docker panel. Nothing is
  contacted while the panel is closed. The plugin's first start
  downloads its packages from PyPI through `uv`, checked against the
  hashes in `main.py.lock`; the plugin's README says so.
- **Trust boundaries:** spec 0016's Tern ↔ plugin boundary, unchanged.
  What the cluster reports is untrusted text: it reaches a command line
  only as a checked name inside an argv Tern shows in full.
- **Residual:** Describe and YAML print whatever the pod's spec holds,
  including environment values, into a terminal pane; scrollback is
  never written to disk (ground rules).

## Acceptance criteria

1. Opening the panel lists the pods of the kubeconfig's current context in that context's namespace (`default` when it has none), each with the ready count, status, restarts and age `kubectl get pods` prints, under a header naming the context and namespace. With no kubeconfig, or a cluster that can't be reached, the panel shows the reason and Refresh.
2. Every request goes to the context and namespace the header names, and every command on a button has `--context=` and `--namespace=`. After `kubectl config use-context other` in a terminal, a Shell preview already shown still names the first context. Choosing a context in the panel leaves the kubeconfig file unchanged byte for byte.
3. Choosing another context lists its pods in its own namespace. Choosing a namespace from the list lists its pods; when listing namespaces is forbidden, typing a namespace into the field does the same.
4. For a pod with containers `app` and `sidecar`, Shell previews `kubectl exec -it --context=… --namespace=… <pod> --container=app -- /bin/sh`, a click on the `sidecar` row changes the command to that container, and typing `/bin/bash` into the field changes the executable. One click on the command button opens the split with no Allow bar; exiting that shell leaves the pod running.
5. Follow logs opens a split showing an existing line and a line the container prints afterwards; closing the split ends that `kubectl`. Describe and YAML each open their split on one click. With the `open_tab` right off, all four command buttons are disabled.
6. With an SSH pane focused the panel shows the same clusters as with a local one. A preview drawn for one pane can't be clicked into running after another pane got the focus: the panel shows that preview again for the new pane, and its button works there.
7. A context named `--kubeconfig=/tmp/x` is listed and, when chosen, appears in a command only as `--context=--kubeconfig=/tmp/x`. A context name with an ESC character can't be chosen, and a pod whose reported name isn't a valid Kubernetes name is listed without actions.
8. A namespace with 250 pods shows 200 and "Showing 200 of 250 pods"; typing `web` into the filter shows only the pods with `web` in their name, including ones beyond the first 200.
9. Switching between two panes sends no request and keeps the chosen context, namespace and pod list. A pod created meanwhile appears after Refresh, and only then.
10. Launching Tern with the sidebar closed starts neither `uv` nor the plugin. Every request the plugin sends is a `GET`, and it starts no `kubectl` itself.

## Open questions

None. The owner answered OQ-047 on 2026-12-03: pods only, read-only, run by `uv` with a client library, this machine's kubeconfig only.
