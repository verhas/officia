# Submit a leave request.
#
# Checks the dates, counts the working days (Monday to Friday, without the
# public holidays of the setting calendar.holidays) and writes them into the
# form's hidden field "days", which it shows. Starlark has no date library,
# so the script computes with days since 1970-01-01.

def _who(signature):
    return signature.split("/")[-1]

def day_number(date):
    """Days since 1970-01-01 of a date written as YYYY-MM-DD."""
    y, m, d = int(date[0:4]), int(date[5:7]), int(date[8:10])
    # Howard Hinnant's days_from_civil: the year starts in March here, so
    # that the leap day is the last day of the year.
    if m <= 2:
        y -= 1
    era = y // 400
    yoe = y - era * 400
    doy = (153 * ((m + 9) % 12) + 2) // 5 + d - 1
    doe = yoe * 365 + yoe // 4 - yoe // 100 + doy
    return era * 146097 + doe - 719468

def working_days(first, last, holidays):
    off = {day_number(h["date"]): True for h in holidays}
    n = 0
    for day in range(day_number(first), day_number(last) + 1):
        # 1970-01-01 was a Thursday, so (day + 3) % 7 is 0 on Mondays,
        # 5 on Saturdays and 6 on Sundays.
        if (day + 3) % 7 < 5 and day not in off:
            n += 1
    return n

def offered(run):
    return _who(run.history[0].by) == run.user.name

def result(run, input):
    form = run.form
    first, last = form.get("first_day"), form.get("last_day")
    if not first or not last:
        fail("Fill in the first and the last day.")
    # Dates written as YYYY-MM-DD compare correctly as text.
    if last < first:
        fail("The last day is before the first.")
    if day_number(last) - day_number(first) > 366:
        fail("A leave request covers a year at most.")
    days = working_days(first, last, run.config.get("calendar.holidays", []))
    if days == 0:
        fail("These days are all on a weekend or a public holiday.")
    form["days"] = days
    form["days_visible"] = True
    if not form.get("employee"):
        form["employee"] = run.user.name
    return "ok"
