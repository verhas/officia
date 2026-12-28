"""Leave request, submit: the dates of a request, and how many working days it takes."""

# This sample shows:
#   - settings: a script reads them from run.config; fake.run(config = …)
#     sets them for the test, the others keep their defaults;
#   - checking a number the script computes and writes into the form;
#   - a shared helper for the dates, so each case says only what differs.
#
# The calendar the cases use: 1 March 2027 is a Monday.
#
#        March 2027
#   Mo Tu We Th Fr Sa Su
#    1  2  3  4  5  6  7
#    8  9 10 11 12 13 14

submit = script("Leave request: submit")

peter = fake.user("peter")

def leave(first, last, holidays = None, user = peter, employee = None):
    """A request peter started, for the days given."""
    form = {"kind": "Annual", "first_day": first, "last_day": last}
    if employee:
        form["employee"] = employee.id
    return fake.run(
        state = "draft",
        form = form,
        history = [fake.step(by = peter, to_state = "draft")],
        user = user,
        # Only what the case names; the setting's default is no holidays.
        config = {"calendar.holidays": holidays} if holidays != None else None,
    )

def days(run):
    """The working days the script counted."""
    return submit.result(run).form["days"]

def test_only_the_requester_submits():
    """Only whoever started the request submits it."""
    expect(submit.offered(leave("2027-03-01", "2027-03-05"))).to_be_true()
    expect(submit.offered(leave("2027-03-01", "2027-03-05", user = fake.user("mia")))).to_be_false()

# Counting the days.

def test_a_working_week_is_five_days():
    """Monday to Friday is five working days, and the form shows them."""
    out = submit.result(leave("2027-03-01", "2027-03-05"))
    expect(out.key).to_be("ok")
    expect(out.form["days"]).to_be(5)
    expect(out.form["days_visible"]).to_be_true()

def test_weekends_do_not_count():
    """Monday to the next Monday is six working days: the weekend between is free."""
    expect(days(leave("2027-03-01", "2027-03-08"))).to_be(6)

def test_one_day():
    """A request may be for a single day."""
    expect(days(leave("2027-03-03", "2027-03-03"))).to_be(1)

def test_public_holidays_do_not_count():
    """A public holiday in the setting calendar.holidays is not a working day."""
    holidays = [{"date": "2027-03-03", "name": "A public holiday"}]
    expect(days(leave("2027-03-01", "2027-03-05", holidays))).to_be(4)

def test_a_holiday_on_a_weekend_changes_nothing():
    """A public holiday that falls on a Saturday takes no working day away."""
    holidays = [{"date": "2027-03-06", "name": "On a Saturday"}]
    expect(days(leave("2027-03-01", "2027-03-08", holidays))).to_be(6)

def test_across_a_leap_day():
    """The count is right across 29 February: 28 Feb 2028 (Monday) to 3 March (Friday) is five days."""
    expect(days(leave("2028-02-28", "2028-03-03"))).to_be(5)

# Refusals.

def test_both_dates_are_needed():
    """Without the first or the last day the request is refused."""
    expect_fail(lambda: submit.result(leave("2027-03-01", None)), contains = "first and the last day")
    expect_fail(lambda: submit.result(leave(None, "2027-03-05")), contains = "first and the last day")

def test_the_last_day_is_not_before_the_first():
    """A request that ends before it starts is refused."""
    expect_fail(lambda: submit.result(leave("2027-03-05", "2027-03-01")), contains = "before the first")

def test_a_year_at_most():
    """A request covers a year at most."""
    expect_fail(lambda: submit.result(leave("2027-01-01", "2028-01-10")), contains = "a year at most")

def test_a_weekend_alone_is_refused():
    """A request for a Saturday and a Sunday asks for no working day, so it is refused."""
    expect_fail(lambda: submit.result(leave("2027-03-06", "2027-03-07")), contains = "weekend")

# What the script fills in.

def test_the_employee_is_the_requester():
    """A request without an employee is the requester's own."""
    expect(submit.result(leave("2027-03-01", "2027-03-01")).form["employee"]).to_be(peter.id)

def test_a_request_for_someone_else_keeps_them():
    """A request filed for someone else keeps the employee it names."""
    sally = fake.user("sally")
    out = submit.result(leave("2027-03-01", "2027-03-01", employee = sally))
    expect(out.form["employee"]).to_be(sally.id)
