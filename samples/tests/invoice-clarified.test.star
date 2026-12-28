"""Supplier invoice, clarified: after a difference is clarified the invoice is matched again, at most three times."""

# This sample shows:
#   - the input of a step: what the user filled in on the step's own form
#     (here: the reason) is the second argument of result();
#   - counting earlier steps of the same kind in the history.

clarified = script("Supplier invoice: clarified")

frank = fake.user("frank", groups = ["Finance"])

def invoice(rounds_before = 0, user = frank):
    """An invoice that differed, and was clarified rounds_before times already."""
    history = [
        fake.step(by = "anna", to_state = "received"),
        fake.step(by = frank, action = "match", result = "mismatch", from_state = "received", to_state = "clarify"),
    ]
    for _ in range(rounds_before):
        history += [
            fake.step(by = frank, action = "clarified", result = "ok", from_state = "clarify", to_state = "received"),
            fake.step(by = frank, action = "match", result = "mismatch", from_state = "received", to_state = "clarify"),
        ]
    return fake.run(
        state = "clarify",
        form = {"supplier": "Paper & Co", "amount": 1030},
        history = history,
        user = user,
    )

# The step's form: what frank wrote when he said it was clarified.
credit_note = {"reason": "The supplier sends a credit note of 30 EUR."}

def test_finance_clarifies():
    """Finance is offered Clarified; others are not."""
    expect(clarified.offered(invoice())).to_be_true()
    expect(clarified.offered(invoice(user = fake.user("paul")))).to_be_false()

def test_back_to_matching():
    """The first clarification sends the invoice back to matching, and the note keeps what was said."""
    out = clarified.result(invoice(), credit_note)
    expect(out.key).to_be("ok")
    expect(out.form["match_note"]).to_be(
        "Clarification 1 of 3: The supplier sends a credit note of 30 EUR.",
    )

def test_the_second_time_too():
    """The second clarification sends it back to matching as well."""
    out = clarified.result(invoice(rounds_before = 1), credit_note)
    expect(out.key).to_be("ok")
    expect(out.form["match_note"]).to_contain("Clarification 2 of 3")

def test_the_third_time_it_is_escalated():
    """The third clarification goes to the managers instead."""
    out = clarified.result(invoice(rounds_before = 2), credit_note)
    expect(out.key).to_be("escalate")
    expect(out.form["match_note"]).to_contain("Clarification 3 of 3")

def test_without_a_reason():
    """A step without input still counts; the note just says nothing more."""
    out = clarified.result(invoice())
    expect(out.form["match_note"]).to_be("Clarification 1 of 3: ")
