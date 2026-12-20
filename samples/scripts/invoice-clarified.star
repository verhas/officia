# A difference was clarified with the supplier: back to matching. The third
# time, the invoice goes to the managers instead ("escalate").
#
# The step's own form (the reason) is the input; what was said goes into the
# invoice's note.

MAX_ROUNDS = 3

def offered(run):
    return "Finance" in run.user.groups

def result(run, input):
    rounds = len([s for s in run.history if s.action == "clarified"]) + 1
    said = input.get("reason", "") if input else ""
    run.form["match_note"] = "Clarification %d of %d: %s" % (rounds, MAX_ROUNDS, said)
    return "escalate" if rounds >= MAX_ROUNDS else "ok"
