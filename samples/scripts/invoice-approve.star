# Approve a supplier invoice for payment.
#
# - Whoever matched the invoice does not approve it too (four eyes).
# - Above 10,000 EUR, and once escalated, only a manager approves.
# - The approver is written into the hidden field "approved_by", which it
#   shows.

LIMIT = 10000

def _who(signature):
    return signature.split("/")[-1]

def offered(run):
    me = run.user.name
    matched_by = [_who(s.by) for s in run.history if s.action == "match"]
    if matched_by and matched_by[-1] == me:
        return False
    if run.state == "escalated" or (run.form and run.form.get("amount", 0) > LIMIT):
        return "Managers" in run.user.groups
    return True

def result(run, input):
    run.form["approved_by"] = run.user.name
    run.form["approved_by_visible"] = True
    return "ok"
