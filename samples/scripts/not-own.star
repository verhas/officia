# Nobody decides on their own request.
#
# Offered to everyone except the person the request is from: whoever
# started the run, or the employee the form names. Reject and Send back of
# the sample workflows use it; their policy action (approve) says who may
# decide at all, this script only takes the requester out.

def _who(signature):
    # A step done by an administrator in someone's name is signed
    # "admin/paul": the acting user is the part after the slash.
    return signature.split("/")[-1]

def offered(run):
    started_by = _who(run.history[0].by)
    # The employee is a Person field: it holds the user's id.
    employee = run.form.get("employee") if run.form else None
    return run.user.name != started_by and run.user.id != employee
