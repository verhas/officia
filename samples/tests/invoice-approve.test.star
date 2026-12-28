"""Supplier invoice, approve: who approves an invoice for payment, and what they are told when they may not."""

# This sample shows:
#   - explained(): what the script said with explain() in the last call. A
#     script that refuses an action should say why, and the test checks it;
#   - the last step of a kind counts: the history is read from the end.

approve = script("Supplier invoice: approve")

frank = fake.user("frank", groups = ["Finance"])
fiona = fake.user("fiona", groups = ["Finance"])
mia = fake.user("mia", groups = ["Managers"])

def matched(by):
    return fake.step(by = by, action = "match", result = "matched", from_state = "received", to_state = "approval")

def invoice(amount, user, state = "approval", matchers = [frank]):
    """An invoice matched by the given people in turn, the last one last."""
    return fake.run(
        state = state,
        form = {"supplier": "Paper & Co", "amount": amount},
        history = [fake.step(by = "anna", to_state = "received")] + [matched(m) for m in matchers],
        user = user,
    )

# Four eyes.

def test_someone_else_approves():
    """Someone other than who matched the invoice approves it."""
    expect(approve.offered(invoice(800, fiona))).to_be_true()
    # Nothing to explain when the action is offered without a condition.
    expect(explained()).to_be("")

def test_not_who_matched_it():
    """Whoever matched the invoice does not approve it, and is told so."""
    expect(approve.offered(invoice(800, frank))).to_be_false()
    expect(explained()).to_be("frank matched this invoice, so someone else approves it.")

def test_the_last_match_counts():
    """Matched again after a clarification: the last one to match does not approve, the first may."""
    expect(approve.offered(invoice(800, fiona, matchers = [frank, fiona]))).to_be_false()
    expect(approve.offered(invoice(800, frank, matchers = [frank, fiona]))).to_be_true()

# Large and escalated invoices.

def test_above_10000_eur_a_manager_approves():
    """Above 10,000 EUR only a manager is offered the approval; others are told why."""
    expect(approve.offered(invoice(12000, fiona))).to_be_false()
    expect(explained()).to_contain("only a manager approves")
    expect(approve.offered(invoice(12000, mia))).to_be_true()

def test_10000_eur_is_not_above():
    """10,000 EUR exactly is not above the limit."""
    expect(approve.offered(invoice(10000, fiona))).to_be_true()

def test_escalated_invoices_go_to_managers():
    """An escalated invoice is approved by a manager, whatever its amount."""
    expect(approve.offered(invoice(50, fiona, state = "escalated"))).to_be_false()
    expect(approve.offered(invoice(50, mia, state = "escalated"))).to_be_true()

def test_a_manager_who_matched_still_does_not_approve():
    """Four eyes holds for managers too."""
    expect(approve.offered(invoice(12000, mia, matchers = [mia]))).to_be_false()
    expect(explained()).to_contain("mia matched this invoice")

# The result.

def test_the_approver_is_written_down():
    """Approving writes the approver into the form and shows it."""
    out = approve.result(invoice(800, fiona))
    expect(out.key).to_be("ok")
    expect(out.form["approved_by"]).to_be("fiona")
    expect(out.form["approved_by_visible"]).to_be_true()
