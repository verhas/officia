# Approve an expense claim, in up to two levels.
#
# Waiting for approval (anyone of the Approval authority):
#   - up to 1,000 EUR one approval is enough: "approved";
#   - above that, Finance checks it as well: "finance".
# Finance check (Finance only):
#   - above 5,000 EUR two different people of Finance approve. The first of
#     them keeps the claim where it is ("more"), the second approves it.
#
# Nobody approves their own claim, nor the same claim twice: whoever
# approved in Waiting for approval does not approve in Finance check too.
# The approvals are counted from the history of the run, never from the
# form: whoever may write the form could change a field, but nobody changes
# the history.

MANAGER_LIMIT = 1000
FOUR_EYES_LIMIT = 5000

def _who(signature):
    return signature.split("/")[-1]

def _approvals(run, state = None):
    """Who approved since the claim was last submitted; in one state, or in all."""
    names = []
    for s in run.history:
        if s.action == "submit":
            # Sent back and submitted again: the approvals start over.
            names = []
        elif s.action == "approve" and (state == None or s.from_state == state):
            names.append(_who(s.by))
    return names

def offered(run):
    me = run.user.name
    if me == _who(run.history[0].by):
        return False
    if run.form and run.form.get("employee") == run.user.id:
        return False
    if me in _approvals(run):
        return False
    if run.state == "finance":
        return "Finance" in run.user.groups
    return True

def result(run, input):
    form = run.form
    amount = form.get("amount", 0)
    everyone = _approvals(run) + [run.user.name]
    form["approvals"] = ", ".join(everyone)
    form["approvals_visible"] = True
    if run.state == "waiting":
        return "approved" if amount <= MANAGER_LIMIT else "finance"
    here = _approvals(run, "finance") + [run.user.name]
    if amount > FOUR_EYES_LIMIT and len(here) < 2:
        return "more"
    return "approved"
