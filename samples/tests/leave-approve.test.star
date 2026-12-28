"""Leave request, approve: who may approve a leave request, and where an approval leads."""

# This sample shows:
#   - out.why and explained(): what the script said with explain(), after
#     result() and after offered();
#   - four eyes across two states: the manager who approved does not also
#     approve for the payroll;
#   - todo(): a rule written down before it is built. It shows yellow.

approve = script("Leave request: approve")

sally = fake.user("sally")
peter = fake.user("peter")
mia = fake.user("mia", groups = ["Managers"])
frank = fake.user("frank", groups = ["Finance"])

def _request(days = 3, kind = "Annual", employee = peter, history = None):
    """A request peter filed for himself, waiting for a manager."""
    return {
        "form": {"employee": employee.id, "kind": kind, "days": days},
        "history": history or [
            fake.step(by = peter, to_state = "draft"),
            fake.step(by = peter, action = "submit", to_state = "manager"),
        ],
    }

def test_a_manager_approves_short_leave():
    """A manager approves three days of annual leave, and it is approved."""
    r = _request()
    run = fake.run(state = "manager", form = r["form"], history = r["history"], user = mia)
    expect(approve.offered(run)).to_be_true()
    expect(approve.result(run).key).to_be("approved")

def test_long_leave_goes_to_payroll():
    """Leave of more than ten days also goes to Finance for the payroll, and says so."""
    r = _request(days = 12)
    run = fake.run(state = "manager", form = r["form"], history = r["history"], user = mia)
    out = approve.result(run)
    expect(out.key).to_be("payroll")
    expect(out.why).to_contain("payroll")

def test_unpaid_leave_goes_to_payroll():
    """Unpaid leave goes to the payroll whatever its length."""
    r = _request(days = 1, kind = "Unpaid")
    run = fake.run(state = "manager", form = r["form"], history = r["history"], user = mia)
    expect(approve.result(run).key).to_be("payroll")

def test_only_managers_approve():
    """Someone who is not a manager is not offered the approval, and is told why."""
    r = _request()
    run = fake.run(state = "manager", form = r["form"], history = r["history"], user = sally)
    expect(approve.offered(run)).to_be_false()
    expect(explained()).to_contain("manager")

def test_nobody_approves_their_own_leave():
    """A manager does not approve leave filed for themselves, even by someone else."""
    r = _request(employee = mia, history = [
        fake.step(by = sally, to_state = "draft"),
        fake.step(by = sally, action = "submit", to_state = "manager"),
    ])
    run = fake.run(state = "manager", form = r["form"], history = r["history"], user = mia)
    expect(approve.offered(run)).to_be_false()
    expect(explained()).to_contain("own leave")

def test_payroll_is_approved_by_someone_else():
    """The manager who approved does not also approve for the payroll (four eyes)."""
    r = _request(days = 12)
    history = r["history"] + [fake.step(by = mia, action = "approve", result = "payroll", to_state = "payroll")]
    expect(approve.offered(fake.run(state = "payroll", form = r["form"], history = history, user = mia))).to_be_false()
    expect(approve.offered(fake.run(state = "payroll", form = r["form"], history = history, user = frank))).to_be_true()

def test_payroll_approval_ends_it():
    """Finance's approval for the payroll ends the request: approved."""
    r = _request(days = 12)
    history = r["history"] + [fake.step(by = mia, action = "approve", result = "payroll", to_state = "payroll")]
    run = fake.run(state = "payroll", form = r["form"], history = history, user = frank)
    expect(approve.result(run).key).to_be("approved")

def test_sent_back_and_submitted_again_starts_over():
    """After a request is sent back and submitted again, the same manager may approve it again."""
    r = _request()
    history = r["history"] + [
        fake.step(by = mia, action = "send_back", to_state = "draft"),
        fake.step(by = peter, action = "submit", to_state = "manager"),
    ]
    run = fake.run(state = "manager", form = r["form"], history = history, user = mia)
    expect(approve.offered(run)).to_be_true()

def test_half_days():
    """Half days count as they are: ten and a half days goes to the payroll."""
    todo("decide whether half days are allowed in the leave form")
