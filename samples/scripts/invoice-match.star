# Match a supplier invoice against what was ordered.
#
# What was ordered is in the filled forms attached to the run, such as the
# main form of a purchase request: every attached filled form with an
# "amount" counts. The invoice matches when the amounts agree within 2 %,
# and at least within 5 EUR. The outcome is written into the hidden field
# "match_note", which it shows.
#
# Matching also relates the invoice to what it bills (see _link): it "bills"
# each attached order, and "belongs to" whatever those orders belong to,
# such as a contract or a project. An order that was attached before and is
# not any more is not billed any more.

TOLERANCE = 0.02
AT_LEAST = 5

def eur(amount):
    """An amount as 1234.50 EUR. Starlark has no round() and no "%.2f"."""
    cents = int(abs(amount) * 100 + 0.5)
    sign = "-" if amount < 0 else ""
    return "%s%d.%s EUR" % (sign, cents // 100, str(100 + cents % 100)[1:])

def _orders(run):
    return [
        a for a in run.attachments
        if a.type == "form-data" and type(a.data) == "dict" and "amount" in a.data
    ]

def _link(run, orders):
    """Relates the invoice to the orders it bills, and to what they belong to."""
    attached = [o.id for o in orders]
    # What the invoice is related to now, from its side.
    mine = [r for r in run.related if r.outgoing]
    billed = [r.id for r in mine if r.kind == "bills"]
    belongs = [r.id for r in mine if r.kind == "belongs-to"]
    for o in orders:
        if o.id not in billed:
            relate("bills", run.form_id, o)
        # One step further: what the order belongs to, the invoice does too.
        for up in related(o, kind = "belongs-to"):
            if up.outgoing and up.id not in belongs:
                relate("belongs-to", run.form_id, up)
                belongs.append(up.id)
    # The script keeps "bills" in step with the attachments; "belongs to"
    # may have been made by hand, so it stays.
    for r in mine:
        if r.kind == "bills" and r.id not in attached:
            unrelate(r)

def offered(run):
    # Nothing to match against before an order is attached; and matching is
    # the work of Finance.
    return len(_orders(run)) > 0 and "Finance" in run.user.groups

def result(run, input):
    form = run.form
    invoiced = form.get("amount", 0)
    ordered = 0
    names = []
    for a in _orders(run):
        ordered += a.data["amount"]
        names.append(a.name)
    difference = abs(invoiced - ordered)
    allowed = max(ordered * TOLERANCE, AT_LEAST)
    matches = difference <= allowed
    form["match_note"] = "Invoiced %s; ordered %s in %s. %s" % (
        eur(invoiced),
        eur(ordered),
        ", ".join(names),
        "It matches." if matches else "It differs by %s." % eur(difference),
    )
    form["match_note_visible"] = True
    _link(run, _orders(run))
    return "matched" if matches else "mismatch"
