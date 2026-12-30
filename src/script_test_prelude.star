# What a workflow test has besides Starlark: see docs/script-tests.md.
# The names starting with _ are built into the server (src/script_test.rs).

def script(path):
    """The script under test, by its path: "Tree/Folder/Name", or relative to the test's folder."""
    name = _script(path)
    return struct(
        name = name,
        path = path,
        offered = lambda run: _call(path, "offered", run, None),
        result = lambda run, input = None: _call(path, "result", run, input),
    )

def _fake_user(name = "someone", groups = [], id = None):
    return struct(id = id or _fake_id("user:" + name), name = name, groups = list(groups))

def _fake_step(action = None, by = None, to_state = None, from_state = None, result = None, input = None, at = "2026-01-01T09:00:00Z", automatic = False, step = None):
    who = by.name if type(by) == "struct" else (by or "someone")
    return {"step": step, "at": at, "by": who, "from_state": from_state, "action": action, "result": result, "to_state": to_state, "input": input, "automatic": automatic}

def _fake_attachment(name = "attachment", kind = "form-data", data = None, id = None):
    return {"id": id or _fake_id("attachment:" + name), "name": name, "type": kind, "data": data}

def _fake_related(relation, name = "related", kind = None, outgoing = True, type = "form-data", data = None, id = None, related = [], relation_id = None):
    """One of run.related: what the run's form is to another object, as "belongs to". related: that object's own relations, for related(…)."""
    return {
        "relation_id": relation_id or _fake_id("relation:" + relation + ":" + name),
        "related": list(related),
        "kind": kind or relation.replace(" ", "-"),
        "relation": relation,
        "outgoing": outgoing,
        "id": id or _fake_id("related:" + name),
        "name": name,
        "type": type,
        "data": data,
    }

def _fake_run(state = "start", form = None, history = [], attachments = [], related = [], user = None, config = None, name = "Test run", version = "1.0.0", step = None, id = None, form_id = None):
    steps = []
    for i, h in enumerate(history):
        h = dict(h)
        if h.get("step") == None:
            h["step"] = i + 1
        steps.append(h)
    c = _config()
    c.update(config or {})
    return struct(
        id = id or _fake_id("run:" + name),
        name = name,
        state = state,
        step = len(steps) if step == None else step,
        version = version,
        form_id = form_id or _fake_id("form:" + name),
        form = form,
        history = steps,
        attachments = list(attachments),
        related = list(related),
        user = user or _fake_user(),
        config = c,
    )

fake = struct(user = _fake_user, step = _fake_step, attachment = _fake_attachment, related = _fake_related, run = _fake_run)

def expect(actual):
    """Checks a value: expect(x).to_be(y)."""

    def no(what):
        _stop("expect", what)

    def to_be(want):
        if actual != want:
            no("expected %s, got %s" % (repr(want), repr(actual)))

    def not_to_be(other):
        if actual == other:
            no("expected anything but %s" % repr(other))

    def to_contain(part):
        if part not in actual:
            no("expected %s to contain %s" % (repr(actual), repr(part)))

    def not_to_contain(part):
        if part in actual:
            no("expected %s not to contain %s" % (repr(actual), repr(part)))

    def to_be_at_least(n):
        if not actual >= n:
            no("expected at least %s, got %s" % (repr(n), repr(actual)))

    def to_be_at_most(n):
        if not actual <= n:
            no("expected at most %s, got %s" % (repr(n), repr(actual)))

    return struct(
        to_be = to_be,
        not_to_be = not_to_be,
        to_be_true = lambda: to_be(True),
        to_be_false = lambda: to_be(False),
        to_be_none = lambda: to_be(None),
        to_contain = to_contain,
        not_to_contain = not_to_contain,
        to_be_at_least = to_be_at_least,
        to_be_at_most = to_be_at_most,
    )

def skip(why = "skipped"):
    """Skips this test, saying why: it shows yellow."""
    _stop("skip", why)

def todo(what = "to do"):
    """Describes behaviour not built yet: it shows yellow."""
    _stop("todo", what)
