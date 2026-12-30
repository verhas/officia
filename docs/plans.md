# Planned, not built

Ideas agreed to be done later, written down on 2026-12-20 so they are not
forgotten. Nothing here exists yet unless it says so.

## Login with a second factor

Built on 2026-12-21: password, sessions, TOTP set up with a QR code. See
[login.md](login.md); what is left is under
[Later: hardening](login.md#later-hardening).

## Settings

Two sets of key-value pairs, each arranged as a tree, such as `ui/theme` or
`mail/smtp/host`:

- **Global settings**, which administrators change in the browser.
- **Settings of each user**, mainly how the browser looks for them: theme,
  columns, sort orders. Today the pages keep such things in the browser's
  local storage, so they do not follow the user to another browser.

A sketch: `settings (path, value jsonb, description)` and
`user_settings (user_id, path, value jsonb)`, `path` like `ui/trees/columns`.

To decide:

- whether a user's value overrides a global one of the same path (likely:
  the user's value, else the global one, else the built-in default), and
  which ones a user may override;
- how values are checked: a JSON schema for each key?
- changes to global settings go into the activity log.

## Standing in for another user

- **Today**: an administrator can act in any user's name in development mode
  (the user switch at the top right), and the activity log shows
  `admin/paul`.
- **Planned**: a right **Can impersonate**, given in a policy entry like other
  rights. Like *change policy*, which may carry a list of the policies it may
  switch to, it carries a list: the users it may stand in for. Each user in
  the list has a flag that says when:
  - **always**, or
  - **when on vacation**: only while that user is marked as on vacation.
- Each user gets a flag **on vacation**, which they or an administrator set
  (perhaps with dates).
- While X stands in for Y, **Y's rights apply**, not X's: X sees and does what
  Y could. The activity log and the histories always show it as
  **X stand-in for Y**.
- What it is for: someone goes on vacation, and a colleague takes over their
  inbox and approvals.
- To decide:
  - where the entry lives: in a policy on each user, once users are objects
    in trees, or in one system policy;
  - whether anyone may stand in for an administrator;
  - whether god mode is off while standing in;
  - whether Y is told, and sees what was done in their name.

## Data on relations

Agreed on 2026-12-29. A relation may carry data of its own, as a form: a
*parent of* relation with "type: mother". The kind would name a form
definition, and each relation of it would hold the filled form. With that,
a relation can be edited, not only removed and made again; and a kind is
more often *parallel*, since two relations of it between the same objects
can say different things. Relation kinds are objects already
([forest.md](forest.md#relation-kinds-are-objects)), so the form can be a
field of the kind's definition, and the reference shows under *From the
content*.

## Relation queries

Drafted on 2026-12-30, not agreed yet. `related(x)` takes one step along
relations; a script that wants the parents, the grandparents and so on
calls it again for each, against the limit of 50 lookups. A **relation
query** names the whole way at once, as a regular expression over
relations, and gives the set of objects at its ends: a *path query*, as
property paths in SPARQL or variable-length patterns in Cypher.

```python
for p in query(run.form_id, "child-of+"):            # parents, grandparents, …
    ...
parts = query(project, "contains{1,3}")               # parts, down three levels
contracts = query(run.form_id, "belongs-to | bills/belongs-to")
```

### The language

A **step** is one relation, read from the side of the object the query is
at:

| Step | Goes to |
|---|---|
| `parent-of` | a kind by its name: the objects this one is *parent of* (its first side to its second) |
| `^parent-of` | the other way: the objects this one is *child of* |
| `child-of` | a side of a kind by its title, written as a name: *child of* is the inverse title of `parent-of`, so the same as `^parent-of` |
| `"child of"` | the same, by the title as people read it |
| `.` | any relation, either way |

A kind's name is tried first, then the titles; a title that two kinds share
is refused, naming both, and the kind's name settles it. For a symmetric
kind (*related to*) the direction does not matter.

Steps combine as in regular expressions, from the tightest binding:

| | Means |
|---|---|
| `a*`, `a+`, `a?` | none or more, one or more, none or one |
| `a{n}`, `a{n,m}`, `a{,m}`, `a{n,}` | exactly n, n to m, up to m, n or more times |
| `^a` | `a` the other way round; `^(a/b)` is `^b/^a` |
| `a/b` | `a`, then `b` from where `a` ended |
| `a \| b` | either |
| `( )` | grouping |
| `a[form-data]` | `a`, ending only at objects of that type; `[form-data, file]` for several |

So `child-of+ | contains{1,3}` is the ancestors, together with the parts down
to three levels: `+` binds tighter than `|`. Spaces between steps do not
count.

### What it gives

- **A set** of objects, each once, without the object it started from:
  the ends of the ways the pattern matches. Each has what an item of
  `related(…)` has about the object (`id`, `name`, `type`, `data`), and
  `depth`, the fewest steps it took. `query(x, "…", paths = True)` adds
  `path`, the relations of one shortest way to it.
- **Order:** nearer first (by `depth`), then by name.
- **Cycles end.** A child that is its own grandparent by mistake is found
  once; `+` and `*` stop when nothing new is reached.
- **What the user may read, only,** at every step: a way does not go
  through an object the user may not read, since what lies behind it would
  tell about it. The same rule as `related(…)`, applied along the way.
- Relations of kinds in the Trash count, as in `run.related`.

### Limits

- One query counts as one lookup against `scripts.max_lookups`.
- `*`, `+` and `{n,}` go at most 20 steps deep (a setting,
  `relations.max_query_depth`), and a query reaches at most 1,000 objects
  (`relations.max_query_objects`); past either it fails with a message that
  says which, rather than give a part of the answer as if it were all.
- A pattern is at most 500 characters.

### How it would run

1. **Parse** the pattern into a small syntax tree, and the names in it into
   kinds and directions; an unknown name or an ambiguous title is an error
   that says where in the pattern.
2. **Compile** it into a finite automaton (Thompson's construction): states,
   and moves labelled with a kind, a direction and the types allowed at the
   end. `a{n,m}` is unrolled; `^` turns the directions round.
3. **Walk** the graph and the automaton together, breadth first, over pairs
   of (object, state): one recursive SQL query, `with recursive`, whose
   moves come as bound arrays (`unnest`), and whose `union` keeps each pair
   once, which is what ends cycles. The read check is the same `can_obj!` as
   in `related`, on every object reached, so an unreadable object ends the
   way there. The object's depth is the step count of the pair first found.
4. Objects reached in an accepting state are the answer.

The SQL stays static, as everywhere: the pattern changes only the bound
arrays.

### Where it is used

- **Scripts:** `query(x, pattern, paths = False)`, in `offered` and
  `result`. The script checker parses a pattern written as a literal and
  underlines its errors; publishing warns about kinds that do not exist.
- **Tests:** what the made-up relations of a `fake.run` give, by the same
  automaton over the fakes, so a test needs no database.
- **The API and agents:** `GET /api/objects/{id}/query?path=…`, and a tool
  for MCP, for questions such as "what belongs to this contract, directly or
  through its orders?".
- **The trees:** a box in the Relations dialog of an object that lists what
  a pattern reaches, with the way to each.

### Open questions

- Conditions on the data at the ends, beyond the type: `[form-data:
  amount > 1000]`. Scripts filter the answer themselves until then.
- Whether references by content (*fills in*, *attached to*) are steps too,
  under fixed names such as `@attached`, so a pattern can go from a run to
  its attachments and on along their relations.
- Whether a query may start from several objects at once: `query([a, b],
  …)`.

