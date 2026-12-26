/* What a new workflow script starts with. */
globalThis.SCRIPT_TEMPLATE=`# Decides whether the action is offered now. Leave it out to always offer it.
def offered(run):
    return True

# Returns the key of the result of the step. Leave it out to take the first.
def result(run, input):
    return "ok"
`;

/* What a new workflow test starts with. */
globalThis.TEST_TEMPLATE=`"""What the script does, in a sentence or two: the report starts with it."""

# The script under test: "Tree/Folder/Name", or a path from this test's folder.
s = script("Name of the script")

mia = fake.user("mia", groups = ["Managers"])

def test_it_is_offered_to_managers():
    """A manager is offered the action."""
    run = fake.run(state = "start", form = {}, user = mia)
    expect(s.offered(run)).to_be(True)
`;
