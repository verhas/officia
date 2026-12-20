# Submit an expense claim.
#
# - Only the person who started the claim submits it.
# - Above 25 EUR a receipt must be attached.
# - Up to 50 EUR, with a receipt, the claim is approved at once: the result
#   "auto" leads straight to Approved. Everything else goes to the Approval
#   authority ("ok").
# - The employee is filled in when it is empty.

RECEIPT_LIMIT = 25
AUTO_LIMIT = 50

def _who(signature):
    return signature.split("/")[-1]

def offered(run):
    # history[0] is step 0, the start of the run.
    return _who(run.history[0].by) == run.user.name

def result(run, input):
    form = run.form
    amount = form.get("amount", 0)
    if amount <= 0:
        fail("Fill in the amount first.")
    if amount > RECEIPT_LIMIT and not form.get("receipt", False):
        fail("Above %d EUR a receipt is needed: attach it to the run and tick “Receipt attached”." % RECEIPT_LIMIT)
    if not form.get("employee"):
        form["employee"] = run.user.name
    if amount <= AUTO_LIMIT:
        form["approvals"] = "approved at once: %d EUR or less, with a receipt" % AUTO_LIMIT
        form["approvals_visible"] = True
        return "auto"
    return "ok"
