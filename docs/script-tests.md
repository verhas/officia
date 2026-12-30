# Testing workflow scripts

A **workflow test** is an item of the type *Workflow test*: Starlark code
that calls [workflow scripts](scripts.md) with made-up runs and checks what
they do. A test also describes its script: each case's docstring says a rule
in a sentence, so the report reads like a specification.

```python
"""Leave request, approve: who may approve a leave request, and where an approval leads."""

approve = script("Leave request: approve")

peter = fake.user("peter")
mia = fake.user("mia", groups = ["Managers"])

def test_a_manager_approves_short_leave():
    """A manager approves three days of annual leave, and it is approved."""
    run = fake.run(
        state = "manager",
        form = {"employee": peter.id, "kind": "Annual", "days": 3},
        history = [fake.step(by = peter, to_state = "draft"),
                   fake.step(by = peter, action = "submit", to_state = "manager")],
        user = mia,
    )
    expect(approve.offered(run)).to_be_true()
    expect(approve.result(run).key).to_be("approved")

def test_half_days():
    """Half days count as they are."""
    todo("decide whether half days are allowed in the leave form")
```

The whole example is
[`samples/tests/leave-approve.test.star`](../samples/tests/leave-approve.test.star);
the development data has it as *Company / Workflows / Leave request:
approve, tests*.

## The script under test

`script("…")` names the script a test calls, by its id or its path:

- `"6f0b3c1e-…"`: its id, which stays when the script is moved, renamed,
  exported and imported. *Insert script…* in the test editor writes it,
  with the script's name in a comment;
- `"Company/Workflows/Leave request: approve"`: from the top, starting with
  the tree's name;
- `"Leave request: approve"`, `"./Leave request: approve"`,
  `"../Leave/Approve"`: from the folder the test is in.

Tests can live in any folder, and one test can call several scripts. Write
the path as plain text: the server finds the scripts before the test runs,
with the rights of whoever runs it. A path it cannot find makes the test
yellow, and says why.

What `script` returns has:

| | |
|---|---|
| `s.offered(run)` | calls the script's `offered` with a copy of `run`: `True` or `False`. A script without `offered` gives `True`. |
| `s.result(run, input = None)` | calls its `result`. The answer has `.key` (the result chosen), `.form` (`run.form` as the script left it), `.why` (what it said with `explain`, as one text), `.related` and `.unrelated` (the relations the step would make and remove, see [Relations](#relations)). |
| `s.name` | the script's name |

Each call gets its own copy of the run, as a workflow step does, so a call
never changes the `run` of the test. The script runs as it would in a
workflow: its top level once, the same built-ins, the same
[limits](settings.md).

## Made-up input: `fake`

Nothing in a test comes from the database: the runs, users and steps are
made up, so a test gives the same answer on every installation, also one
without those users.

| | |
|---|---|
| `fake.user(name, groups = [], id = None)` | a user only the test knows. The id is made from the name: `fake.user("mia").id` is the same in every call and every run, and nobody's real id. |
| `fake.run(state = "start", form = None, history = [], attachments = [], related = [], user = None, config = None, name = "Test run", version = "1.0.0")` | the `run` a script gets. `config` starts with the settings' defaults, which `config = {…}` changes. `step` counts the history. `run.id` and `run.form_id` are made from the name. |
| `fake.step(action = None, by = None, to_state = None, from_state = None, result = None, input = None, at = "2026-01-01T09:00:00Z")` | one step of `run.history`. `by` is a fake user, or a signature such as `"admin/paul"`. Leave `action` out for the start. |
| `fake.attachment(name = "attachment", kind = "form-data", data = None)` | one of `run.attachments`. |
| `fake.related(relation, name = "related", kind = None, outgoing = True, type = "form-data", data = None, related = [], relation_id = None)` | one of `run.related`: what the run's form is to another object, as `fake.related("belongs to", name = "Contract 7", data = {"limit": 1000})`. `fake.run(related = […])` takes them. `related = […]` is that object's own relations, for `related(…)`. `kind` is made from `relation` (`"belongs-to"`), the ids from the names. |

### Relations

A script's `related(x)` finds, in a test, what the made-up run says: the
run's `related` for `run.id` and `run.form_id`, and for an object of
`run.related`, the `related` it was made with, down to any depth. Every
other object has no relations. Give an attachment relations by making a
`fake.related` with the same `id`:

```python
printers = fake.attachment(name = "Printers", data = {"amount": 1000})
contract = fake.related("belongs to", name = "Framework contract")
# The run bills the printers order, which belongs to the contract.
billed = fake.related("bills", id = printers["id"], related = [contract])
run = fake.run(attachments = [printers], related = [billed])
```

What a step relates and removes is in the answer of `s.result(…)`, in order;
nothing is related for real:

```python
out = match.result(run)
expect(out.related).to_be([{"kind": "belongs-to", "from": run.form_id, "to": contract["id"]}])
expect(out.unrelated).to_be([])        # relation_id of each one removed
```

`offered` relates nothing, as in a workflow. Whether the user may relate is
not tested: that is the access policies', and a test has no database.

## Checks

| | |
|---|---|
| `expect(x).to_be(y)` | `x == y`. Also `not_to_be`, `to_be_true`, `to_be_false`, `to_be_none`, `to_contain`, `not_to_contain` (texts, lists, dictionaries), `to_be_at_least`, `to_be_at_most`. |
| `expect_fail(lambda: s.result(run), contains = "…")` | the script must refuse with `fail(…)`, with a message that contains the text. |
| `explained()` | what the script said with `explain` in the last call, as one text: `expect(explained()).to_contain("own leave")`. |
| `skip("why")` | the test does not run now. |
| `todo("what")` | behaviour described but not built yet. |

Functions whose names start with `test_` are the cases, run in the order
written, each on its own with the limits of a script call. Other functions
are helpers. The test's own docstring, at the top, says what it is about.

## Green, red, yellow

| | |
|---|---|
| 🟢 **Passed** | every check held. |
| 🔴 **Failed** | a check did not hold, or the script refused (`fail`) or failed where the test did not expect it. |
| 🟡 **To do**, **Skipped** | `todo(…)`, `skip(…)`. |
| 🟡 **Broken** | the test itself is wrong: an error in its own code, a script it cannot find. It tells nothing about the script. |

A test object is green when none of its cases failed or broke.

## Running tests

- **In the editor** (*Edit* on a test): **▶ Run the tests**, or Ctrl+Enter,
  runs the text as it is, saved or not; ▶ next to a case runs that one again.
  Clicking a line number goes there.
- **From the trees:** **Run tests** in the right-click menu of a test, a
  workflow script (the tests that call it), a workflow (the tests that call
  any of its scripts) or a folder (every test in it and below). *Run* opens
  the report of a test. The report lists red first, then yellow, then green.
- **Publishing a workflow** runs the tests that call its scripts first, as
  the setting `scripts.tests_before_publish` says: `off`; `warn`, the
  default, publishes and names the tests that do not pass; `require`
  publishes only when none fails or is broken.
- **AI agents** run them with `POST /api/tests/run` (read-only agents too),
  and the guide `making` asks them to test every script they write.

## The API

| | |
|---|---|
| `POST /api/tests/check` `{"source"}` | problems, the cases (`tests`) and the paths of the scripts it calls; nothing runs |
| `POST /api/tests/run-source` `{"source", "test"?, "only"?}` | runs a text; `test` is the saved test it belongs to, whose folder relative paths start from; `only` runs one case |
| `POST /api/tests/run` `{"target"}` | runs the tests of a test, a script, a workflow or a folder: `{"tests": [{"id", "name", "path", "scripts", "doc", "cases": [{"name", "doc", "status", "message", "line"}], "problem", "line"}]}` |

The code is in `src/script_test.rs`; the names a test has besides
Starlark's are written in Starlark in `src/script_test_prelude.star`.

## The samples

[`samples/tests`](../samples/tests) has a test for each sample script; the
development data puts them next to their scripts in *Company / Workflows*.
Each shows another way of testing, and says so at the top:

| Test | Shows |
|---|---|
| [`not-own`](../samples/tests/not-own.test.star) | the parts of a test, on the smallest script: read it first |
| [`expense-submit`](../samples/tests/expense-submit.test.star) | refusals with `expect_fail`; what a script writes into the form; limits on both sides of the edge |
| [`expense-approve`](../samples/tests/expense-approve.test.star) | a history built by helpers; several rows checked in one case |
| [`leave-submit`](../samples/tests/leave-submit.test.star) | settings in `run.config`: public holidays |
| [`leave-approve`](../samples/tests/leave-approve.test.star) | `explained()` and `out.why`; four eyes; `todo` |
| [`invoice-match`](../samples/tests/invoice-match.test.star) | attachments; relations: what a step relates and unrelates, and objects with relations of their own for `related(…)` |
| [`invoice-clarified`](../samples/tests/invoice-clarified.test.star) | the input of a step, from its own form |
| [`invoice-approve`](../samples/tests/invoice-approve.test.star) | an explanation for each refusal |

A case that checks several rows does it in a loop, and puts the row into
the check, so a failure says which row:
`expect([amount, out.key]).to_be([amount, want])`.

## Later

Table-driven tests, in the style of Cucumber or GreenPepper, for people who
do not program: rows of a form, a user and the expected outcome, on the same
machinery.
