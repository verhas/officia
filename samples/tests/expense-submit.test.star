"""Expense claim, submit: what a claim needs before it goes for approval, and which claims are approved at once."""

# This sample shows:
#   - expect_fail: the script must refuse, with a message that says why;
#   - out.form: what the script wrote into the form;
#   - limits tested on both sides of the edge (25 and 26 EUR, 50 and 51 EUR).

# A path without a tree starts at this test's folder.
submit = script("Expense claim: submit")

sally = fake.user("sally")
mia = fake.user("mia", groups = ["Approval authority"])

def _claim(amount, receipt = False, user = sally, employee = None):
    """A claim sally started, still a draft, as the given user sees it."""
    form = {"amount": amount, "receipt": receipt, "description": "Taxi to the customer"}
    if employee:
        form["employee"] = employee.id
    return fake.run(
        state = "draft",
        form = form,
        history = [fake.step(by = sally, to_state = "draft")],
        user = user,
    )

# Who may submit.

def test_whoever_started_the_claim_submits_it():
    """Only the person who started the claim is offered Submit."""
    expect(submit.offered(_claim(100, user = sally))).to_be_true()
    expect(submit.offered(_claim(100, user = mia))).to_be_false()

# Refusals. result() called with a claim the script refuses raises the
# refusal; expect_fail catches it and checks that its message contains the
# text given. A lambda wraps the call so that expect_fail makes it.

def test_the_amount_is_needed():
    """A claim of nothing is refused."""
    expect_fail(lambda: submit.result(_claim(0)), contains = "amount")

def test_a_receipt_is_needed_above_25_eur():
    """Above 25 EUR the claim needs a receipt: 26 EUR without one is refused."""
    expect_fail(lambda: submit.result(_claim(26)), contains = "receipt is needed")

def test_25_eur_needs_no_receipt():
    """25 EUR is not above the limit: no receipt is needed."""
    expect(submit.result(_claim(25)).key).to_be("auto")

# Where the claim goes. result() answers with .key, the result chosen,
# which the workflow maps to the next state.

def test_small_claims_are_approved_at_once():
    """Up to 50 EUR, with a receipt, the claim is approved at once, and the form says so."""
    out = submit.result(_claim(50, receipt = True))
    expect(out.key).to_be("auto")
    # .form is the run's form as the script left it.
    expect(out.form["approvals"]).to_contain("approved at once")
    expect(out.form["approvals_visible"]).to_be_true()

def test_larger_claims_go_for_approval():
    """From 51 EUR the claim goes to the Approval authority."""
    out = submit.result(_claim(51, receipt = True))
    expect(out.key).to_be("ok")
    expect(out.form).not_to_contain("approvals")

# What the script fills in.

def test_the_employee_is_filled_in():
    """A claim without an employee is sally's own, who submits it."""
    out = submit.result(_claim(80, receipt = True))
    expect(out.form["employee"]).to_be(sally.id)

def test_a_named_employee_stays():
    """A claim for someone else keeps the employee it names."""
    peter = fake.user("peter")
    out = submit.result(_claim(80, receipt = True, employee = peter))
    expect(out.form["employee"]).to_be(peter.id)

def test_the_test_s_run_does_not_change():
    """Each call gets its own copy of the run: what the script writes does not reach the test's run."""
    run = _claim(80, receipt = True)
    submit.result(run)
    expect(run.form).not_to_contain("employee")
