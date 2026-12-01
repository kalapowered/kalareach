// The reporter that the conformance report gives a `node --test` step: it writes the events that the
// report reads, one JSON object on each line, after a first line that names the Node that ran. The
// objects keep Node's own names for the fields.
//
//   node --test --test-reporter=<this file> --test-reporter-destination=<output> <file>...

const text = (value) => JSON.stringify(value) + '\n'

// The first line of what a failure says. Node wraps the error that a test threw as the failure's
// `cause`, which is a string when the file itself failed.
function firstLine(failure) {
  const cause = failure.cause
  const said = cause instanceof Error ? cause.message : (cause ?? failure.message)
  return String(said ?? '').split('\n')[0]
}

export default async function* (source) {
  yield text({ type: 'node:version', version: process.versions.node })
  for await (const { type, data } of source) {
    if (type !== 'test:start' && type !== 'test:pass' && type !== 'test:fail') continue
    const { name, nesting, line, column, file, skip, todo, details } = data
    const kept = { name, nesting, line, column, file, skip, todo }
    if (details) {
      kept.details = { type: details.type }
      const failure = details.error
      if (failure) {
        const { failureType, exitCode, signal } = failure
        kept.details.error = { failureType, exitCode, signal, message: firstLine(failure) }
      }
    }
    yield text({ type, data: kept })
  }
}
