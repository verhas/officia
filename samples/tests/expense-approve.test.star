"""Expense claim, approve: who approves a claim, and how many approvals it takes."""

# This sample shows:
#   - building the history of a run with helpers, step by step;
#   - testing amount limits with a small table of rows in one case;
#   - four eyes: the same person does not approve twice.
#
# The approval levels: up to 1,000 EUR one approval; above, Finance checks
# too; above 5,000 EUR two people of Finance approve.

approve = script("Expense claim: approve")

sally = fake.user("sally")                                # files the claim
mia = fake.user("mia", groups = ["Approval authority"])
frank = fake.user("frank", groups = ["Finance"])
fiona = fake.user("fiona", groups = ["Finance"])
fred = fake.user("fred", groups = ["Finance", "Approval authority"])

# The history helpers. A claim's history is a list of steps; each helper
# returns the steps to add, so a case reads as the story of the claim.

def submitted(by = sally):
    """The claim was started and submitted: it waits for approval."""
    return [
        fake.step(by = by, to_state = "draft"),
        fake.step(by = by, action = "submit", from_state = "draft", to_state = "waiting"),
    ]

def approved(by, state, to_state):
    """Someone approved the claim in a state."""
    return [fake.step(by = by, action = "approve", from_state = state, to_state = to_state)]

def claim(amount, state, history, user):
    return fake.run(
        state = state,
        form = {"employee": sally.id, "amount": amount},
        history = history,
        user = user,
    )

# Waiting for approval.

def test_the_claimant_does_not_approve():
    """Whoever filed the claim is not offered the approval."""
    expect(approve.offered(claim(200, "waiting", submitted(), sally))).to_be_false()

def test_nor_the_employee_it_is_for():
    """A claim filed for sally by someone else is not approved by sally either."""
    run = claim(200, "waiting", submitted(by = mia), sally)
    expect(approve.offered(run)).to_be_false()

def test_where_one_approval_leads():
    """Up to 1,000 EUR one approval is enough; above it, Finance checks the claim."""

    # One case, several rows: amount, and where mia's approval leads. The
    # row's amount goes into the check too, so a failure says which row.
    rows = [
        (200, "approved"),
        (1000, "approved"),
        (1001, "finance"),
        (8000, "finance"),
    ]
    for amount, want in rows:
        out = approve.result(claim(amount, "waiting", submitted(), mia))
        expect([amount, out.key]).to_be([amount, want])

def test_the_approvers_are_written_down():
    """The form lists who approved, and shows the list."""
    out = approve.result(claim(200, "waiting", submitted(), mia))
    expect(out.form["approvals"]).to_be("mia")
    expect(out.form["approvals_visible"]).to_be_true()

# Finance check.

def test_only_finance_checks():
    """In the Finance check only Finance is offered the approval."""
    history = submitted() + approved(mia, "waiting", "finance")
    expect(approve.offered(claim(3000, "finance", history, frank))).to_be_true()
    expect(approve.offered(claim(3000, "finance", history, fake.user("paul")))).to_be_false()

def test_finance_approves_up_to_5000_eur_alone():
    """Up to 5,000 EUR one approval of Finance ends it."""
    history = submitted() + approved(mia, "waiting", "finance")
    out = approve.result(claim(5000, "finance", history, frank))
    expect(out.key).to_be("approved")
    expect(out.form["approvals"]).to_be("mia, frank")

def test_above_5000_eur_two_of_finance_approve():
    """Above 5,000 EUR the first approval of Finance keeps the claim there; the second approves it."""
    history = submitted() + approved(mia, "waiting", "finance")
    expect(approve.result(claim(6000, "finance", history, frank)).key).to_be("more")

    history = history + approved(frank, "finance", "finance")
    out = approve.result(claim(6000, "finance", history, fiona))
    expect(out.key).to_be("approved")
    expect(out.form["approvals"]).to_be("mia, frank, fiona")

def test_nobody_approves_twice():
    """Whoever approved once is not offered the approval again: in Finance, nor in the same state."""
    # fred is in both groups: he approved as the Approval authority.
    history = submitted() + approved(fred, "waiting", "finance")
    expect(approve.offered(claim(6000, "finance", history, fred))).to_be_false()

    history = history + approved(frank, "finance", "finance")
    expect(approve.offered(claim(6000, "finance", history, frank))).to_be_false()
    expect(approve.offered(claim(6000, "finance", history, fiona))).to_be_true()

def test_submitting_again_starts_over():
    """A claim sent back and submitted again needs every approval again, from anyone."""
    history = (
        submitted() +
        approved(mia, "waiting", "finance") +
        [fake.step(by = frank, action = "send_back", from_state = "finance", to_state = "draft"),
         fake.step(by = sally, action = "submit", from_state = "draft", to_state = "waiting")]
    )
    run = claim(3000, "waiting", history, mia)
    expect(approve.offered(run)).to_be_true()
    expect(approve.result(run).form["approvals"]).to_be("mia")
