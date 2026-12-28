"""Supplier invoice, match: an invoice is matched against what was ordered, within a tolerance."""

# This sample shows:
#   - attachments: fake.attachment() puts filled forms, files or anything
#     else on the run, as people attach them to a real one;
#   - checking a text the script writes, in parts (to_contain) or whole.
#
# The rule: the invoice matches when it differs from the orders by at most
# 2 %, and in any case by at most 5 EUR.

match = script("Supplier invoice: match")

frank = fake.user("frank", groups = ["Finance"])
paul = fake.user("paul")

def order(name, amount):
    """A filled purchase request attached to the run."""
    return fake.attachment(name = name, kind = "form-data", data = {"amount": amount})

def invoice(amount, attachments, user = frank):
    return fake.run(
        state = "received",
        form = {"supplier": "Paper & Co", "number": "2027-0042", "amount": amount},
        history = [fake.step(by = "anna", to_state = "received")],
        attachments = attachments,
        user = user,
    )

printers = order("Purchase request: printers", 1000)

# Who matches, and when.

def test_finance_matches():
    """Finance is offered the match once an order is attached."""
    expect(match.offered(invoice(1000, [printers]))).to_be_true()

def test_only_finance():
    """Others are not offered it."""
    expect(match.offered(invoice(1000, [printers], user = paul))).to_be_false()

def test_nothing_to_match_without_an_order():
    """Without an order attached there is nothing to match against."""
    expect(match.offered(invoice(1000, []))).to_be_false()

def test_other_attachments_are_not_orders():
    """A file, or a filled form without an amount, is not an order."""
    others = [
        fake.attachment(name = "Scan of the invoice.pdf", kind = "file"),
        fake.attachment(name = "Delivery note", data = {"delivered": "2027-03-01"}),
    ]
    expect(match.offered(invoice(1000, others))).to_be_false()

# Matching.

def test_within_2_percent_it_matches():
    """1,015 EUR invoiced for 1,000 ordered is within 2 %: it matches."""
    out = match.result(invoice(1015, [printers]))
    expect(out.key).to_be("matched")
    expect(out.form["match_note"]).to_be(
        "Invoiced 1015.00 EUR; ordered 1000.00 EUR in Purchase request: printers. It matches.",
    )
    expect(out.form["match_note_visible"]).to_be_true()

def test_beyond_2_percent_it_differs():
    """1,030 EUR invoiced for 1,000 ordered is 3 % more: it differs, and the note says by how much."""
    out = match.result(invoice(1030, [printers]))
    expect(out.key).to_be("mismatch")
    expect(out.form["match_note"]).to_contain("It differs by 30.00 EUR.")

def test_less_than_ordered_differs_too():
    """An invoice for much less than was ordered differs as well."""
    expect(match.result(invoice(900, [printers])).key).to_be("mismatch")

def test_small_orders_get_5_eur():
    """For small orders 5 EUR is allowed, though more than 2 %: 104 EUR for 100 matches, 106 does not."""
    toner = order("Purchase request: toner", 100)
    expect(match.result(invoice(104, [toner])).key).to_be("matched")
    expect(match.result(invoice(106, [toner])).key).to_be("mismatch")

def test_several_orders_add_up():
    """An invoice for several orders is matched against their sum, and the note names them all."""
    toner = order("Purchase request: toner", 99.5)
    out = match.result(invoice(1099.5, [printers, toner]))
    expect(out.key).to_be("matched")
    expect(out.form["match_note"]).to_contain("ordered 1099.50 EUR")
    expect(out.form["match_note"]).to_contain("printers, Purchase request: toner")
