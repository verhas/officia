/* What a new workflow script starts with. */
globalThis.SCRIPT_TEMPLATE=`# Decides whether the action is offered now. Leave it out to always offer it.
def offered(run):
    return True

# Returns the key of the result of the step. Leave it out to take the first.
def result(run, input):
    return "ok"
`;
