# ADR-2500: Template drift

- **Status:** Accepted
- **Related:** [ADR-1500](1500-module.md), [ADR-2200](2200-architecture.md)
- **Decides:** `tabkit template-drift` compares every file of a project with every version in the history of its template, on demand, and it gates nothing.

## Context

A project made from a template pins the template commit in `flake.lock`. The `template-drift` check of [ADR-1500](1500-module.md) compares only the shared files of `template/shared.txt` with that commit. An update reads the diff from the old pin to the new pin, so a change that an earlier update missed never shows again.

Two projects showed what follows. Some files equaled template versions older than the pin. Some template files from before the pin never arrived. Some files equaled versions after the pin. The pin named a version that the files were not on.

A project is free to stay on an old version. It updates only when it chooses to. A project holds no file that exists only for the template.

## Decision

**The check reads the whole history.** `tabkit template-drift` is a command of the binary of [ADR-2200](2200-architecture.md). It takes the template with its full git history, from `--source` or from a clone in `$XDG_CACHE_HOME/tabkit/template/`. It reads the first-parent history to the newest commit. It never trusts the pin. It matches each project file with every version of the same path.

**It compares with a target.** The target is the pin by default, or the commit of `--to`. Each template path of the target is in one state:

| State | The project file |
| --- | --- |
| Current | Equals the target |
| At the pin | Equals the pinned version, and the target changed it |
| Behind the pin | Equals a version older than the pin |
| Ahead of the pin | Equals a version newer than the pin |
| Changed | Equals no version. A line that an older version had and the target dropped is a removed line |
| Missing | Is not in the project, though the target has it |
| Deleted | Is still in the project, though the template deleted it |
| Renamed | Is still at the old path, though the template moved it. The new path is not reported as missing |

**The project names come from the caller.** `--name TEMPLATE=PROJECT` gives a value that the project used in place of a template value, and `--path TEMPLATE=PROJECT` gives a path prefix. The check turns each project value back into the template value before it compares. A file also matches when its raw text equals a version, as a template can hold a project value. The check never guesses a name.

**A choice of the project is an argument.** `--keep` names a template path or folder that the project decides on its own. The check also reads the existing `.config/template-keep.txt`. A kept path shows in the report, and it is not a finding.

**The exit code says whether the project matches the target.** It is 0 when no file needs a look, 1 when one does, and 2 for an error. A changed file needs a look only when it holds a removed line. `--json` prints the full result.

**No gate runs it.** A project runs it when it updates, as its update guide says. No check, recipe, or workflow of a project runs it.

## Consequences

The check needs the network the first time, and each time it fetches again. With `--source`, it runs offline.

A removed line is a hint, not proof. A project can keep a line on purpose, and the owner decides.

A file matches a version only when the text is the same. A file with one changed line is changed, and the closest version shows how far behind it is.

## Rules

- `tabkit template-drift` never trusts the pin. It matches each file with every version in the history of the template. `(CI: test)`
- A name or a path that the project changed comes from `--name` and `--path`, never from a guess.
- No project file exists only for this check.
- No gate of a project runs this check.
