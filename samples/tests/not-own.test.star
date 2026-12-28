"""Not on your own request: nobody decides on a request that is their own."""

# This is the first sample to read: it shows every part of a workflow test
# on the smallest script. The others build on it:
#
#   not-own.test.star             the parts of a test (this file)
#   expense-submit.test.star      refusals (expect_fail) and what a script writes into the form
#   expense-approve.test.star     a history of steps, built by helpers; limits tested at the edges
#   leave-submit.test.star        settings (run.config): public holidays
#   leave-approve.test.star       explanations (explained, out.why), four eyes, todo
#   invoice-match.test.star       attachments: what the run holds besides its form
#   invoice-clarified.test.star   the input of a step: its own small form
#   invoice-approve.test.star     several rules, each with its explanation
#
# The text at the very top, in triple quotes, says what the whole test is
# about. The report shows it as the title.

# 1. The script under test.
#
# script() takes the path of a workflow script. This one is written from
# the top: the tree, the folders, the name. A path without the tree, such
# as "Not on your own request", starts at the folder this test is in; the
# other samples use that shorter form. Write the path as plain text, not
# built up from pieces: the server looks for the script before it runs the
# test.
not_own = script("Company/Workflows/Not on your own request")

# 2. Made-up users.
#
# fake.user() makes a user that exists only in this test. Nothing is read
# from the database: the test gives the same answer on every installation,
# whether or not a "peter" works there. The id is made from the name, so
# peter.id is the same in every test and every run.
peter = fake.user("peter")
sally = fake.user("sally")
mia = fake.user("mia", groups = ["Managers"])

# 3. Helpers.
#
# Functions whose names do not start with test_ are helpers. This one makes
# the run every case starts from: a request that peter started and
# submitted. fake.step() is one step of the run's history; the first one,
# without an action, is the start of the run.
def _request(user, employee = None, started_by = peter):
    return fake.run(
        state = "approval",
        form = {"employee": employee.id} if employee else {},
        history = [
            fake.step(by = started_by, to_state = "draft"),
            fake.step(by = started_by, action = "submit", to_state = "approval"),
        ],
        user = user,
    )

# 4. The cases.
#
# Each function whose name starts with test_ is one case. Its docstring
# states one rule in a sentence: read one after the other in the report,
# they describe the script. expect(value) checks a value; a check that does
# not hold makes the case red, and the report shows the line.

def test_someone_else_decides():
    """Anyone but the requester is offered the decision."""
    expect(not_own.offered(_request(user = mia))).to_be_true()
    expect(not_own.offered(_request(user = sally))).to_be_true()

def test_not_whoever_started_it():
    """Whoever started the run does not decide on it."""
    expect(not_own.offered(_request(user = peter))).to_be_false()

def test_not_the_employee_it_is_for():
    """The employee the form names does not decide either, even when someone else started the run."""
    run = _request(user = sally, employee = sally, started_by = peter)
    expect(not_own.offered(run)).to_be_false()

def test_acting_in_someone_s_name_counts_as_them():
    """A step an administrator did in peter's name (signed "admin/peter") counts as peter's."""
    run = fake.run(
        state = "approval",
        form = {},
        # by can also be a signature, as the history stores it.
        history = [fake.step(by = "admin/peter", to_state = "draft")],
        user = peter,
    )
    expect(not_own.offered(run)).to_be_false()

def test_a_run_without_a_form():
    """A run with no form is still decided by anyone but whoever started it."""
    run = fake.run(form = None, history = [fake.step(by = peter)], user = mia)
    expect(not_own.offered(run)).to_be_true()
