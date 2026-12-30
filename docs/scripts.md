# Writing workflow scripts

A guide to the scripts of workflows: what a script sees, what it may do, the
patterns that come up again and again, and three sample workflows that use
them. The design behind it is in [`workflow.md`](workflow.md); the scripts
of the samples are in [`samples/scripts/`](../samples/scripts).

## In short

A script is an object of type *Workflow script*, written in
[Starlark](https://github.com/bazelbuild/starlark/blob/master/spec.md), a small
dialect of Python. An action of a workflow may name one script (in the
workflow designer: the action's *Script*); several actions may share one. A
script has one or both of two functions:

```python
def offered(run):
    """Whether the action is offered now: True or False."""
    return True

def result(run, input):
    """The key of the action's result, which picks the next state."""
    return "ok"
```

- **`offered(run)`** runs whenever someone looks at the run, for each action
  in its state, and again just before the step. `False` hides the action and
  refuses the step. Without it the action is always offered (to those with
  its right).
- **`result(run, input)`** runs when someone does the step, after the
  action's form was checked. It returns the key of one of the action's
  results; the workflow's transitions say where that result leads from the
  current state. Without it the step takes the first result. It may change
  the main form, see below.

**Publishing copies the scripts.** A run uses the copy in its workflow
version, so editing a script changes nothing until the workflow is published
again.

**A script has no authority of its own.** It runs with the rights of the
user who looks or acts: it sees what that user may see, and its changes need
what that user may do. The workflow's policy actions (who may *approve*, who
may *write*) are the coarse rule; a script narrows them down, it never
widens them.

**Scripts stay small.** A script decides one step: whether an action is
offered, which result it has, a few fields it fills in. A dozen lines is
typical, a hundred is a lot. A script that keeps growing is doing work that
belongs elsewhere: in the server as a feature, in a form's own rules, or in
a workflow with more states. That is also why the editor has no language
server, only what a short text needs.

## What a script sees

### `run`

| Attribute | What it is |
|---|---|
| `run.id`, `run.name` | The run's id (text) and name |
| `run.state` | The key of the state it is in, such as `"waiting"` |
| `run.step` | The step number: 0 at the start, one more with every step |
| `run.version` | The workflow version the run uses, such as `"1.0.0"` |
| `run.form` | The main form's data as a dictionary, or `None` when the user may not read it |
| `run.form_id` | The main form's id, for [`relate`](#relations) |
| `run.history` | The steps so far, oldest first (see below) |
| `run.attachments` | The attached objects the user may read (see below) |
| `run.related` | The objects the run or its main form is related to, that the user may read (see below) |
| `run.user.name` | The user who looks or acts |
| `run.user.id` | Their id, as Person and People fields store users |
| `run.user.groups` | The names of their groups and roles, groups inside groups included |
| `run.config` | Settings for scripts, by key, such as `run.config["calendar.holidays"]`, a list of `{"date", "name"}`, `"calendar.week_start"` and `"ui.time_zone"` ([settings.md](settings.md)) |

Each item of **`run.history`** has:

| Attribute | What it is |
|---|---|
| `step` | Its number; `run.history[0]` is the start of the run |
| `at` | When, as `"2026-12-20T09:15:00Z"` (UTC; such texts compare correctly) |
| `by` | Who: a user name, or `admin/paul` when an administrator acted in paul's name |
| `from_state`, `action`, `result`, `to_state` | The step; `None` for step 0 except `to_state` |
| `input` | What was filled into the action's form, a dictionary, or `None` |
| `automatic` | True for steps the system did (epsilon actions) |

Each item of **`run.attachments`** has `id`, `name`, `type` (such as
`"form-data"` for a filled form or `"note"`) and `data`: a dictionary for a
filled form, the text of a text item, else `None`.

Each item of **`run.related`** is a [relation](forest.md#relations) of the
run's main form (or of the run) to another object:

| Attribute | What it is |
|---|---|
| `relation` | What the form is to the other object, as people read it: `"belongs to"` |
| `kind`, `outgoing` | The relation kind's name, and whether the form is its first object |
| `id`, `name`, `type` | The other object |
| `data` | Its content, as for attachments |
| `relation_id` | The relation's own id, for [`unrelate`](#relations) |

A relation whose kind is in the Trash is still listed; one whose kind was
deleted for good is gone, with the kind. `related(…)` gives the relations of
any other object in the same form; see [Relations](#relations).

### `input`

What the user filled into the action's form for this step, as a dictionary;
`None` when the action has no form. Only `result` gets it. The sample action
form *Reason for a decision* has one field, `reason`:

```python
said = input.get("reason", "") if input else ""
```

## What a script may do

### Choose the result

Return one of the action's result keys. A key the action does not have makes
the step fail. Every result needs a transition from every state the action is
in, even one that cannot happen there; the designer's check says which are
missing.

### Change the main form

`result` may change `run.form`; the changes are written into the main form
in the step's transaction:

```python
run.form["employee"] = run.user.id       # set a field (a Person field holds the user's id)
run.form.pop("note")                      # remove one
```

- Only fields the form defines may be set. A field the form does not have
  makes the step fail.
- The user needs write on the main form, else the step fails. This is how
  the samples' policies are set up: whoever approves may write the form.
- The changes go onto the form as it is when the step is saved, field by
  field, so someone else's change to another field meanwhile is kept.
- A field with *Record who last changed it* is signed with the user.
- **Hidden fields.** A field the designer marks *Hidden until the workflow
  shows it* has a companion `X_visible`. People cannot fill or see the field
  until a script sets it:

  ```python
  run.form["days"] = 10
  run.form["days_visible"] = True
  ```

- Changes made in `offered` are dropped. A finished run's main form does not
  change any more.

### Refuse, and say why

`fail("…")` stops the step; nothing changes, and the user sees the text,
headed by the action's title:

```python
if amount > 25 and not form.get("receipt", False):
    fail("Above 25 EUR a receipt is needed.")
```

shows *Submit: Above 25 EUR a receipt is needed.* Prefer `fail` in `result`
to `False` in `offered` when the user can fix the cause: a hidden button
explains nothing. Use `offered` for who may act, and `fail` for what is
wrong with the data. A `fail` (or any error) in `offered` shows the action
disabled, in red, with the message.

### Explain why

`explain("…")` says why, in words for the people using the workflow, and the
script goes on. Call it as often as needed; the texts are shown together.

```python
def offered(run):
    me = run.user.name
    matched_by = [_who(s.by) for s in run.history if s.action == "match"]
    if matched_by and matched_by[-1] == me:
        explain(me + " matched this invoice, so someone else approves it.")
        return False
    return True
```

- **In `offered`, returning `False`:** the run's page lists the action
  under the state as *Why not “Approve”: frank matched this invoice, so
  someone else approves it.* Without an explanation the action is simply not
  there. A step tried anyway is refused with the explanation:
  *“Approve” is not offered now: frank matched …*
- **In `offered`, returning `True`:** the text shows under the action's
  button, for a hint such as *Above 10,000 EUR: a manager approves.*
- **In `result`:** the text is kept with the step, and the run's history
  shows it under the step: *Unpaid leave … also goes to Finance for the
  payroll.* Scripts see it nowhere; it is for people.
- What a script explains before it fails is dropped: `fail`'s message says
  why already.
- At most 20 explanations a call are kept, each up to 1,000 characters.

Tests can check an explanation: see [script-tests.md](script-tests.md).

## Relations

A script reads the [relations](forest.md#relations) of the run and of any
object it reaches, and makes and removes relations as part of a step. Three
built-ins, besides `run.related`:

| Built-in | What it does | Where |
|---|---|---|
| `related(x, kind = None)` | The relations of the object `x`, as `run.related` has them for the run | `offered` and `result` |
| `relate(kind, from, to)` | Relates two objects when the step is taken: `from` is to `to` what the kind's title says | `result` |
| `unrelate(r)` | Removes a relation when the step is taken | `result` |

### Reading and following relations

`run.related` holds the relations of the run and its main form. `related(x)`
gives the relations of any object, in the same form, so a script follows a
chain of relations one call at a time:

```python
# The invoice belongs to an order; what does the order belong to?
for order in [r for r in run.related if r.kind == "bills"]:
    for up in related(order, kind = "belongs-to"):
        if up.outgoing:
            explain("%s belongs to %s." % (order.name, up.name))
```

- `x` is an id, or anything with an `id`: an item of `run.related`, of
  `related(…)` or of `run.attachments`, or `run` itself. `run.form_id` is the
  main form.
- `kind` keeps the relations of one kind, by its name (`"belongs-to"`),
  both ways round; `outgoing` says which way. Without `kind`, all of them.
- Only relations to objects the user may read are there, as everywhere. When
  the user may not read `x`, or there is no such object, the list is empty:
  a script cannot tell an object it may not read from one that does not
  exist.
- At most 500 relations come back, the oldest first.
- Each call reads the database while the step waits, so a script may call it
  at most 50 times per call of `offered` or `result` (the setting
  `scripts.max_lookups`); one more fails the script. Following a long chain,
  or every relation of every relation, is what the limit stops; see
  [plans.md](plans.md#relation-queries) for queries along relations.

### Making and removing relations

```python
def result(run, input):
    attached = [o.id for o in run.attachments]
    billed = [r.id for r in run.related if r.kind == "bills"]
    for o in run.attachments:
        if o.id not in billed:
            relate("bills", run.form_id, o)     # the invoice bills the order
    for r in run.related:
        if r.kind == "bills" and r.id not in attached:
            unrelate(r)                         # an order taken off
    return "matched"
```

- `relate(kind, from, to)`: `kind` is the kind's name; `from` and `to` are
  ids or anything with an `id`, as for `related`. The kind's title says what
  `from` is to `to`: `relate("belongs-to", run.form_id, contract)` makes the
  form *belong to* the contract. For the inverse, swap the two.
- `unrelate(r)`: `r` is an item of `run.related` or of `related(…)`, or a
  `relation_id`.
- Nothing happens while the script runs. The script's calls are collected,
  and done in order when the step is saved, in the step's transaction with
  the result and the form's changes: all of it happens, or none.
- They need what relating by hand needs, for the user who acts: read and
  Relate on both objects, read on the kind, the kind not in the Trash,
  the types the kind allows. Two objects related by a kind that is not
  [parallel](forest.md#relations) cannot be related by it again, so check
  `run.related` first; a relation that is gone already cannot be removed.
  When any of them cannot be done, the step is refused and nothing changes:
  *the script of “Match with the order” cannot change a relation: you may
  not relate “Price list 2026.csv” to other objects: its access policy does
  not give you Relate*. The workflow's policies must give Relate to those who
  take the step.
- `relate` and `unrelate` in `offered` do nothing: looking at a run changes
  nothing.
- At most 100 a step.
- The run's history shows what the step related and unrelated, under the
  step, naming the objects the reader may read.

Tests check what a step relates in `out.related` and `out.unrelated`, and
give made-up objects relations of their own for `related(…)`: see
[script-tests.md](script-tests.md#relations).

## The language

Starlark is Python without the parts that reach outside: no imports, no
files, no network, no clock. What a script knows comes from `run`,
`input` and `related(…)`.

- There: `def`, `if`/`elif`/`else`, `for` over lists, dictionaries and
  `range(...)`, list and dictionary comprehensions, `lambda`, f-strings,
  recursion, `%` formatting with `%s` and `%d`; `len`, `str`, `int`,
  `float`, `bool`, `abs`, `min`, `max`, `sorted`, `reversed`, `enumerate`,
  `zip`, `any`, `all`, `type`, `hasattr`, `getattr`, `fail`, `explain`,
  `related`, `relate`, `unrelate`, `struct`; the usual
  methods of texts, lists and dictionaries (`split`, `join`, `startswith`,
  `get`, `append`, `pop`, …).
- Not there: `while` (loop over a `range` instead), `round`, `%.2f`
  (see `eur()` in [`invoice-match.star`](../samples/scripts/invoice-match.star)),
  dates (see `day_number()` in
  [`leave-submit.star`](../samples/scripts/leave-submit.star)), `load` of
  other scripts, JSON, regular expressions.
- Names that start with `_` are a convention for helpers; only `offered` and
  `result` are called. Constants at the top (`LIMIT = 1000`) are the place
  for a company's numbers.
- Numbers from forms are integers or floats as typed: `349` and `349.5`.
- Limits of one call: 3 seconds, a million loop rounds and calls, 64 MiB, calls 200 deep; the settings `scripts.max_*` change them.

The script editor checks the syntax, names that do not exist and the two
functions while you type, and underlines what is wrong; publishing refuses a
script that does not compile. Errors when it runs say the line.

The editor is [CodeMirror 6](https://codemirror.net) with Python's
highlighting, which fits Starlark. **Ctrl+Space** offers what fits where the
cursor is: after `run.` the fields of the run, after `run.user.` those of the
user, and after a name that loops over `run.history`, `run.attachments`,
`run.related` or `related(…)` those of a step, an attachment or a relation; elsewhere `run`, `input`, the built-ins and
the script's own names, and `def offered`/`def result` when they are missing.
Hovering over a name explains it. The explanations are in
[`web/common/script-api.json`](../web/common/script-api.json); keep them in
step with this guide. CodeMirror is bundled into one file,
`web/common/codemirror.js`; `just codemirror` rebuilds it from
[`tools/codemirror/`](../tools/codemirror).

## Patterns

### Who did a step

A step done by an administrator in someone's name is signed `admin/paul`.
Compare the part after the slash:

```python
def _who(signature):
    return signature.split("/")[-1]

started_by = _who(run.history[0].by)
```

### Nobody decides on their own request

```python
def offered(run):
    employee = run.form.get("employee") if run.form else None   # a Person field: an id
    return run.user.name != _who(run.history[0].by) and run.user.id != employee
```

[`not-own.star`](../samples/scripts/not-own.star) is this alone, shared by
the *Reject* and *Send back* actions of the samples.

### Only some groups

The policy action says who may act at all; a script narrows it to a state or
an amount:

```python
if run.state == "finance":
    return "Finance" in run.user.groups
```

When a whole state belongs to one group, prefer giving the state an access
policy of its own ([workflow.md](workflow.md#access-policies-of-states)): the
designer then checks that somebody can act there, which it cannot do for a
script. The leave request's *Payroll check* works that way.

### Count from the history, not from the form

Whoever may write the main form could change any of its fields, but nobody
changes the history. So decide on approvals by counting steps:

```python
def _approvals(run, state):
    names = []
    for s in run.history:
        if s.action == "submit":
            names = []                    # sent back and submitted again: start over
        elif s.action == "approve" and s.from_state == state:
            names.append(_who(s.by))
    return names
```

Writing the outcome into a form field, as `approvals` in the expense claim,
is for people to read; the script never trusts it.

### Several approvals: a step that stays

An action whose result leads back to the same state collects approvals.
`offered` refuses whoever approved already; `result` returns `"more"` until
enough people did:

```python
here = _approvals(run, "finance") + [run.user.name]
if amount > 5000 and len(here) < 2:
    return "more"            # finance → finance
return "approved"            # finance → approved
```

Two people pressing at once is safe: one step waits for the other, and its
script runs again on the run as the first left it.

### Branch on the data

```python
if run.state == "waiting":
    return "approved" if amount <= 1000 else "finance"
```

The results of an action are the branches; the transitions say where each
leads from each state.

### Use what is attached

```python
orders = [a for a in run.attachments
          if a.type == "form-data" and type(a.data) == "dict" and "amount" in a.data]
```

An attachment the user may not read is not in the list, so a script should
not conclude that something is missing only because it does not see it.

### Use what it is related to

```python
contracts = [r for r in run.related if r.relation == "belongs to" and r.type == "form-data"]
if contracts and run.form["amount"] > contracts[0].data.get("limit", 0):
    explain("It is above the limit of %s." % contracts[0].name)
    return False
```

The same holds as for attachments: what the user may not read is not there.

### Follow relations further

```python
def _contracts(run):
    """The contracts of the projects the form belongs to."""
    out = []
    for p in [r for r in run.related if r.kind == "belongs-to" and r.outgoing]:
        out += [c for c in related(p, kind = "belongs-to") if c.outgoing and c.type == "form-data"]
    return out
```

Each `related` call is a lookup; a loop over a loop adds up quickly against
the limit of 50.

### Keep relations in step with the run

A script that relates also keeps its relations up to date: relate what is
missing, unrelate what no longer holds, and leave alone what people relate
by hand. Give the script a kind of its own (*bills* in the supplier invoice)
so it knows which relations are its to remove. See `_link` in
[`invoice-match.star`](../samples/scripts/invoice-match.star).

### Count rounds and escalate

```python
rounds = len([s for s in run.history if s.action == "clarified"]) + 1
return "escalate" if rounds >= 3 else "ok"
```

### Who gets it next

A state names a group to hand the run to: one person the user picks when the
step is done, or the whole group (*handover_all*), where the first who takes
it over owns it. The person is picked before the script runs, so from one
state, one action may lead to at most one state that hands over to a picked
person. Handing over to a whole group has no such limit.

## The sample workflows

`just reset` and `just dev` create them (the scripts are in
[`samples/scripts/`](../samples/scripts), the folder *Company / Workflows*;
the runs in *Company / Requests* and *Company / Finance / Supplier
invoices*). The demo users and their groups are listed in `src/dev.rs`:
sales people start with *s*, Finance with *f*, managers with *m*, Production
with *p*; smaug, fmungo and pmoss are managers too.

### Expense claim

```
Draft ──Submit──┬─ok──▶ Waiting for approval ──Approve──┬─approved─▶ Approved
                │      (Approval authority)            └─finance──▶ Finance check ──Approve──┬─approved─▶ Approved
                └─auto─▶ Approved                                   (Finance)                └─more─────▶ Finance check
      Reject ▶ Rejected · Send back ▶ Draft (from both waiting states)
```

- [`expense-submit.star`](../samples/scripts/expense-submit.star): only the
  person who started it submits; a receipt above 25 EUR (`fail` otherwise);
  up to 50 EUR approved at once; fills in the employee.
- [`expense-approve.star`](../samples/scripts/expense-approve.star): not your
  own claim, not twice, not in both states; up to 1,000 EUR one approval,
  above that Finance too,
  above 5,000 EUR two different people of Finance. Writes who approved into
  the hidden field *Approved by*, and shows it.

Try it: as **saul**, open *Trade fair Vienna* (1,840 EUR) in *Requests* and
submit it. As **mia** approve it: it goes to Finance. As **frank** approve:
done. Change the amount to 7,200 EUR in a new claim to need frank and
francis.

### Leave request

```
Draft ──Submit──▶ With the manager ──Approve──┬─approved─▶ Approved
                  (a manager, picked)         └─payroll──▶ Payroll check ──Approve──▶ Approved
                                                           (Finance)
      Reject ▶ Rejected · Send back ▶ Draft
```

- [`leave-submit.star`](../samples/scripts/leave-submit.star): checks the
  dates, counts the working days without a date library and without the
  public holidays of `run.config["calendar.holidays"]`, writes them into
  the hidden field *Working days* and shows it.
- [`leave-approve.star`](../samples/scripts/leave-approve.star): managers
  approve; unpaid leave or more than 10 working days goes to Finance as well,
  where someone other than the approving manager approves (four eyes: fmungo
  is a manager and in Finance, and may approve one of the two, not both).
- Access policies of its states: *Draft* puts a request under **Requests**,
  wherever it was started; *Payroll check* puts it under **Payroll**, where
  only Finance approves. In *Requests* the Approval authority may switch a
  request to *Payroll*, in *Payroll* Finance may switch it back to
  *Requests* (sending it back), and nothing else.

Try it: as **peter**, submit *Leave peter January* and pick **mia**: 10
working days. Make it *Unpaid* in a new request, and Finance has to approve
too. A request may be started in *Production* too: it is listed there, but
it is under *Requests*. In *Purchases*, whose policy lets nobody change
policies, it cannot be started.

### Supplier invoice

```
Received ──Match with the order──┬─matched──▶ Waiting for approval ──Approve for payment──▶ Approved for payment
   ▲                             │            (Approval authority)
   │                             └─mismatch─▶ Clarifying ──Clarified──┬─ok───────▶ Received
   └─────────────────────────────────────────────────────────────────┘└─escalate─▶ Escalated (Managers) ──Approve──▶ …
      Reject ▶ Rejected (from both waiting states)
```

- [`invoice-match.star`](../samples/scripts/invoice-match.star): offered to
  Finance once an order is attached; adds up the amounts of the attached
  filled forms and matches within 2 % (at least 5 EUR); writes the outcome
  into the hidden field *Matching*. It relates the invoice to the orders it
  bills (the kind *bills*), unrelates orders taken off since an earlier
  match, and follows each order's *belongs to* one step further: the
  invoice belongs to the same contract or project. Finance has Relate on
  *Supplier invoices* and *Purchases* for it.
- [`invoice-clarified.star`](../samples/scripts/invoice-clarified.star):
  takes the reason from the step's form into the note; the third
  clarification escalates.
- [`invoice-approve.star`](../samples/scripts/invoice-approve.star): whoever
  matched it does not approve it; above 10,000 EUR, and once escalated, only
  managers.

Try it: as **frank**, open *Office Depot 2026-3317* in *Finance / Supplier
invoices*; Sally's purchase request is attached, 349 EUR. Match it: the
history shows *Related: … bills …*, and the invoice's Relations list the
order. Frank may not approve it now; **francis** may.

### Tested

`the_scripted_sample_workflows_work` in `src/tree.rs` goes through every
branch of the three: the refusals, the four-eyes rules, the escalation, and
the relations matching makes, removes and is refused.

Inside Officia, a **workflow test** tests a script without running a
workflow: *Leave request: approve, tests* in *Company / Workflows*
([`samples/tests/leave-approve.test.star`](../samples/tests/leave-approve.test.star))
describes every rule of the leave approval, and runs from its editor or with
**Run tests** on the script, the workflow or the folder. See
[script-tests.md](script-tests.md).
