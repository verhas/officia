# Workflows

The design agreed on 2026-12-16. Built so far: definitions, the editor, checks
and versions, runs and their screen,
hand-over to a group (steps 1 to 4 of the order of work).

A **workflow** (type `workflow-definition`) is an object, like a form
definition. A **workflow run** (type `workflow-instance`) is an instance of it,
as a filled form is an instance of a form definition.

## Principles

- **The workflow has no authority of its own; the user has.** Every step is
  done by a user with that user's rights, scripts included. A workflow helps
  the flow and automates on top of the access policies; it never gets around
  them. Changing a form inside a run or outside it is the same thing to the
  policies. An installation that wants a form changed only through its
  workflow sets the form's policy so.
- **Anyone with the right may act**, not only the run's owner: when the owner
  is on holiday, someone else may stand in.
- **Every step is one transaction**, and the database checks that it is a
  valid step. A step is never undone; a workflow may offer a step that goes
  back.
- **Administrators can do anything.**

## The definition

A workflow is a set of named **states**, one of them the **start state**.

Each state offers **actions**. An action is defined once and attached to any
number of states. In a run, an action is a button.

An action has one or more **results**. Without scripts there is one, `ok`.
For every `(state, action, result)` there is a **next state**, which may be
the same state (a reflexive step).

An action has:

- **a policy action**, the right a user needs on the run to perform it. These
  are actions of the access-policy system (`approve`, `submit`, …), shared by
  workflows that mean the same thing by them. The editor offers the existing
  ones; administrators add new ones.
- optionally **an action form**, a form definition of type
  `workflow-action-form`. It collects the input of the step. Users cannot
  create instances of it elsewhere.
- later, **a filter script** (Starlark): whether the action is offered now,
  for example depending on the attached objects.
- later, **a result script** (Starlark). It reads the step's data (the run,
  its main form, its attachments, the action form's input), may change the
  main form and the other attached objects, with the acting user's rights,
  and returns the result, which selects the next state. Example: a finance
  manager approves, the script sees the amount is above a limit and returns
  `needs-more-approval`, leading to a state that asks for another approval.

A state may name **a hand-over**: a group. When a step leads to that state,
the user picks someone from the group, and the run and its main form are
offered to that person, as with any hand-over. With `"handover_all": true` the
step offers them to **the whole group** instead and nobody is picked: every
member who may accept them has them in the inbox, and the first to take one
gets both. A step that stays in its state does not offer them to the group
anew.

A state with no actions is an **end state**. A run that reaches one is
finished and read only.

### Access policies of states

A state may name **an access policy**, a reference to a policy object
(`"policy": "<policy id>"`). Entering that state puts the run and its main
form under that policy. There is no policy for the workflow as a whole and no
lock: like any object, the run and its form are governed by the policy they
have, and whoever that policy lets change it may change it by hand, without
god mode.

- **The switch is part of the step**, in the same transaction. The user on
  whose behalf the step runs must be allowed to make it by hand, under the
  current policy of the run and of the main form: change-policy on each, read
  on the new policy, and the new policy among those the entry's list of
  allowed policies names, if it has one. The step calls the same check as the
  policy dialog (`access::may_set_acl`), so a step can never do what its user
  could not do by hand. If the switch is not allowed, **the whole step is
  refused**, with a message naming the policy.
- An object already under the policy is left alone; a step that stays in its
  state switches nothing.
- **Starting a run** works the same way. The run and its main form are made
  in the folder, under the folder's policy; if the start state names a
  policy, the starter must be allowed, under the folder's policy and as the
  owner they become, to put them under it, or starting is refused. The
  run's entry in the folder (its leaf) keeps the folder's policy: the folder
  decides where a run is listed, the states decide who may act on it.
- An **automatic step** switches like any other, on behalf of the user it
  happens for; for one who may not, it waits for one who may.
- The step's history records the policy it gave (`workflow_steps.policy_id`);
  the run's screen shows it.
- The policy is referenced, not copied into a published version: fixing a
  policy fixes every open run under it.

States before the first one that names a policy are under the policy of the
folder the run was started in, which the designer cannot know. Naming a
policy on the start state removes that uncertainty.

### Epsilon actions

An **epsilon action** has one result, changes nothing but the state, and is
performed automatically. It is how a newer minor version retires a state:
the state stays, nothing leads to it any more, and an epsilon action takes
runs still in it to a new state. It is a lazy, delayed conversion of a run
between versions.

- It runs in its own transaction, whenever the system does anything with the
  run (opening it, a step, a script), before that.
- Its target state must not be the source state of another epsilon action,
  so there are no chains.
- It is recorded as a step, marked automatic, by the user whose operation
  triggered it.

### Checks

The editor refuses to publish a definition with:

- no start state, or more than one;
- a `(state, action, result)` with no next state;
- an action attached to no state;
- an epsilon action leading to a state with an epsilon action;
- in a minor or patch version, a state of an earlier version of the same
  major missing.

It warns about states nothing leads to (except retired ones with an epsilon
action).

It checks the access policies of states too, following the transitions to
see which policies a run can be under in each state:

- **error:** a state names a policy that does not exist or that the user may
  not read; publishing needs read on every policy the definition names;
- **error, a dead end:** in a state that is not an end state, the policy in
  force gives nobody the right any of its actions needs;
- **error, a blocked switch:** a transition enters a state with another
  policy, and under the policy it leaves nobody who may do the action also
  holds change-policy towards the new policy and read on it;
- **warning:** only a role, such as Owner, may do a state's actions, so a
  hand-over must bring the run to the right person;
- **warning:** states whose policy depends on the folder a run is started in;
- **warning:** the start state's policy gives neither Owner nor Everyone read,
  so whoever starts a run may not see it.

"Nobody" is judged on the users of the groups as they are when checking:
groups are expanded to their members, nested ones too, and a role counts as
anyone. So it catches the plain mistakes, such as a run started in a folder
whose policy lets nobody approve, not every possible one. A policy edited
later, or changed by hand on a run, can still stop a run; the run's history
and the activity log show who changed what.

### The stored definition

The content of a `workflow-definition` object is the draft, JSON like this. It
may be incomplete; a wrong shape is refused when saving.

```json
{
  "title": "Purchase approval", "description": "",
  "form": "<form definition id>",
  "start": "draft",
  "states": [{ "key": "waiting", "title": "Waiting", "handover": "<group id>",
               "policy": "<policy id>", "x": 310, "y": 160 }],
  "actions": [{ "key": "approve", "title": "Approve", "epsilon": false, "right": "approve",
                "form": "<action form id>", "states": ["waiting"],
                "results": [{ "key": "ok", "title": "OK" }] }],
  "transitions": [{ "state": "waiting", "action": "approve", "result": "ok", "to": "approved" }],
  "based_on": "1.0.0"
}
```

States, actions and results are known by their keys; titles may change freely.
Changing the key of a published state counts as removing the state.
`based_on` is the version the draft was made from, and is not part of a
published version. `x` and `y` place a state in the diagram.

The editor is `/workflow-designer/?object=<id>` (`&view=1` to only look). The
checks and the version rules are in `src/workflow.rs`; the server applies them
when publishing, whatever the editor shows. Publishing needs the right *Publish* on the
workflow.

Deleting a published state in the editor offers to **retire** it instead: what
led to it leads to another state, and an epsilon action takes its runs there.

## Versions

Workflows are versioned `M.m.p` (semver). Published versions are frozen; edits
go to a draft, and publishing freezes it as a new version.

- A **patch or minor** version (fix, small change) applies to runs already
  going: a run uses the newest version of its major.
- A **major** version applies only to runs started from it; older runs keep
  the newest version of their own major.

An older major can still be fixed: load its version into the draft (*Versions*,
*Edit from here*), change it and publish it as the next version of that major.
A version that changes nothing is refused.

When publishing, the editor suggests `M.m.(p+1)`, or `(M+1).0.0` when a state
of the previous version is missing. Within one major, every state of an
earlier version still exists (retired ones lead on by an epsilon action), so a
run is never in a state its version does not know.

## Runs

A run is created in a folder, like any object, and starts at once: step 0, in
the start state. Its **main form**, a filled form of the workflow's form
definition, is created with it in the same folder (picking an existing filled
form may come later). The main form holds the run's data, besides its state.

Other objects are **attached** to the run: filled forms, files, other runs.
From the run's screen the user opens them, possibly editing them in other
tabs. An object the user cannot read is shown as attached but cannot be
opened.

The step number is 0 at the start and grows by one with every step, a
reflexive or automatic step too.

### A step

1. Perform due epsilon actions (each in its own transaction).
2. In one transaction: lock the run (`select … for update`); check that the
   action is offered in the run's **current** state, in the version the run
   uses, and that the user has its policy action on the run; run the result
   script; check the relations it makes and removes, and the policy switch
   of the next state, if it names a policy; move the run to the next state;
   raise the step number; record the step; make and remove the relations;
   write the changes to the main form; switch the policy; do the hand-over.

Two users pressing at once is not a special case: one transaction wins, and
the other is checked against the state the first one left. If that state does
not offer the action, the step fails. If it does (a reflexive step), it is
performed: this is how several approvals are collected. Sally approves and
the run stays in *Waiting for approval*; frank approves, and the result script
sees two approvals and leads on to *Approved*. So a script trusts only the
stored data, never what the user saw.

### Starting and changing a run

`POST /api/nodes/{id}/runs` starts a run of a published workflow, in one
transaction with its main form. It needs write on the folder and read on the
workflow, and, when the start state names a policy, what switching to it
needs (see *Access policies of states*); a folder that limits its types must take both workflow runs and
filled forms. A run is not data: it is never created, saved, retyped or
duplicated like other objects, only moved on by `POST /api/objects/{id}/run/step`.
Its main form keeps its type and form. `src/runs.rs` does all this.

A step that hands over needs hand-over on the run and its main form, unless
the chosen person owns both already. The offers end when the run leaves the
state. The person may act without taking over, if the policy lets them.

A finished run takes no steps and no attachments, and its main form does not
change any more, inside or outside the run's screen.

A run asks for the action forms copied into its version, see *Scripts*. Each
step keeps a copy of the form beside the answers as well, so the history stays
readable. The form definition behind the main form is not copied.

The screen is `/workflow-run/?object=<id>`. The main form and the action forms
are the form designer's page in a frame (`&embed=1`, `&ask=1`). A step saves
unsaved changes in the main form first, and does nothing if that fails.

### Parallel work

Parallel branches are not in the model. Run them as separate workflows: for
example a legal approval form and a financial approval form, related to the
main form, each with its own workflow. The approval runs are attached to the
main run, and a step waits until both are finished.

### Hidden fields

A script sets `X_visible` of the main form with the acting user's rights: the
show/hide call needs write on the filled form. Saving a form still never changes `X_visible`: showing a field is a
deliberate act, not part of filling in.

## Tables

| Table | What it holds |
|---|---|
| `objects`, type `workflow-definition` | The workflow and its draft definition (JSON) |
| `workflow_versions` | Each published version: workflow, `major`, `minor`, `patch`, the frozen definition, when, by whom; unique per workflow and version |
| `objects`, type `workflow-instance` | The run: name, owner, policy, hand-over, like any object |
| `workflow_runs` | Run, workflow, major version, current state, step number, main form. Finished means its state offers no action |
| `workflow_attachments` | Run, object, attached at step, by whom |
| `workflow_steps` | Immutable, one per step: run, step number, when, login and acting user, version used, from state, action, result, to state, the action form's input (JSON, if any) and that form, automatic or not, whom it was handed to; unique per run and step. Step 0 records the start |

The action form's input lives in its step row: immutable, related to the run,
with the step number and the time.

## Scripts

Built, with import and export from files and a linked directory (see
`docs/import-export.md`). **How to write scripts, with patterns and three
sample workflows, is in [`scripts.md`](scripts.md).**

A script is an object of type `workflow-script`, written in Starlark. Like any
object it has folders, an access policy, an owner and a history. An action of
a workflow refers to one script; several actions may share it. A script has
two functions, both optional:

- `offered(run)` decides whether the action is offered now;
- `result(run, input)` returns the key of the action's result.

**Publishing copies** the text of the scripts, and the action forms, into the
published version, where they are frozen. A run uses those copies only, so
editing a script or a form changes nothing until the workflow is published
again, which copies them anew. Scripts run with the rights of whoever does the
step; without the copy, anyone who may edit a script could run code with a
manager's or an administrator's rights.

**Publish** is a right of its own on the workflow; write is no longer enough.
Publishing also needs read on the scripts and forms it copies.

Publishing refuses scripts that do not compile, and a script with neither
function. A result the action does not have can only show when the script
runs: the step then fails and changes nothing.

When a run finishes, its **main form locks**: neither scripts nor people
change it.

Scripts do not load other scripts for now.

### Running

A script **runs as the user** who looks at the run or does the step, so it
sees what that user may see. Its `run` has:

| Attribute | What it is |
|---|---|
| `id`, `name`, `state`, `step`, `version` | The run |
| `form_id` | The main form's id |
| `form` | The main form as a dictionary; `None` when the user may not read it |
| `history` | The steps, each with `step`, `at`, `by`, `from_state`, `action`, `result`, `to_state`, `input`, `automatic` |
| `attachments` | Those the user may read: `id`, `name`, `type`, `data` (a filled form, or a text) |
| `related` | The relations of the run and its main form to objects the user may read: `relation_id`, `kind`, `relation`, `outgoing`, and the other object's `id`, `name`, `type`, `data` |
| `user` | `name` and `groups` (the groups and roles of the user) |

`input` is what was filled in for the step, `None` without an action form.

- **`offered`** runs whenever the run's screen is shown and before a step. When
  it returns false the action is not shown, and a step of it is refused. When
  it fails the action is shown, disabled and red, with the error as the
  reason. Without `offered` the action is always offered. Its changes to
  `run.form` are dropped.
- **`result`** runs when the step is done, after the action form was checked.
  It returns the key of a result; without `result` the step takes the first.
  It may change `run.form`: the changes are written into the main form in the
  step's transaction, onto the form as it is then, and they need write on the
  main form. A field the main form does not have is refused; a changed field
  with `X_filled_by` is signed by the user. Setting `X_visible` shows or hides
  a field. If it fails, or returns a result the action does not have, the step
  fails and nothing changes.
- **Relations.** `related(x, kind)` looks up the relations of any object
  while either function runs, with the user's rights; `relate(kind, from,
  to)` and `unrelate(r)` in `result` make and remove relations in the step's
  transaction, needing Relate on both objects, as by hand. The step's record
  keeps them (`workflow_steps.relations`), and the history shows them. See
  [scripts.md](scripts.md#relations).
- **Limits** of one call: 3 seconds, a million loop rounds and calls, 64 MiB of
  Starlark memory, 200 nested calls, and 50 relation lookups. Each call runs on a thread of its own.
  These stop mistakes, not an attacker: whoever may publish a workflow is
  trusted not to write a script that eats the server's memory.

Who gets the run next is chosen before the step, when the result is not known
yet. So the states one action leads to, from one state, may include at most
one that hands the run over to a chosen person; the check refuses more. The
chosen person counts only when the result leads to that state.

An action names its script in the draft as `"script": "<id>"`. A published
version holds the copies: `"scripts": {id: {name, source}}` and
`"forms": {id: schema}`. They are left out of what a run's screen gets, as not
everyone who sees a run may read the scripts. `src/script.rs` checks a script
without running any of it: its syntax, names that do not exist, and the two
functions. A script can be at most 64 KiB, or less if the setting
`scripts.max_kib` says so. The editor is
`/script-editor/?object=<id>`.

How scripts and the other definitions come from and go to files is drafted in
`docs/import-export.md`.

## Later

- Scripts that change attached objects, not only the main form.
- Queries along relations, such as `query(x, "child-of+ | contains{1,3}")`:
  see [plans.md](plans.md#relation-queries).
- Shared script libraries through `load`.
- Timers and escalation (steps performed by the system).
- Picking an existing filled form as a run's main form.

## Order of work

1. Definitions, the editor, checks and versions.
2. Runs and steps, without scripts.
3. The run screen: state, actions, attachments, history.
4. Hand-over to a group.
5. Starlark scripts: stored and frozen, then running.
