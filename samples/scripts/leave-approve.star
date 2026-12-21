# Approve a leave request.
#
# A manager approves. Unpaid leave, and leave of more than 10 working days,
# then also goes to Finance for the payroll ("payroll"). That state puts the
# run under the policy "Payroll", which lets only Finance approve, so the
# script need not check. Nobody approves their own leave.

PAYROLL_DAYS = 10

def _who(signature):
    return signature.split("/")[-1]

def offered(run):
    me = run.user.name
    if me == _who(run.history[0].by):
        return False
    if run.form and run.form.get("employee") == me:
        return False
    if run.state == "payroll":
        return True
    return "Managers" in run.user.groups

def result(run, input):
    form = run.form
    long_or_unpaid = form.get("kind") == "Unpaid" or form.get("days", 0) > PAYROLL_DAYS
    if run.state == "manager" and long_or_unpaid:
        return "payroll"
    return "approved"
