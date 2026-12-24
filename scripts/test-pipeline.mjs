// Control-flow tests for the build pipeline's workflow script.
//
// .claude/workflows/beacon-slice-run.js decides when a task is clean, when a fix
// loop gives up, and when the run stops for a human. Those rules are cheap to
// break in an edit and expensive to discover mid-slice, so this drives the
// script body with scripted fake agents and checks every branch.
//
// Usage: node scripts/test-pipeline.mjs
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import assert from 'node:assert/strict'

const src = readFileSync(fileURLToPath(new URL('../.claude/workflows/beacon-slice-run.js', import.meta.url)), 'utf8')
  .replace(/^export const meta/m, 'const meta')
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor
const body = new AsyncFunction('args', 'agent', 'parallel', 'pipeline', 'phase', 'log', 'budget', 'workflow', src)

const sha = (c) => c.repeat(40)
const ARGS = { worktree: '/w', branch: 'b', base: sha('a'), head: sha('b'), plan: 'p.md', spec: 's.md', ledger: 'l.md', quickGate: 'scripts/gate.sh --quick --skip fmt' }
const red = { test: 't', commit: 'c', result: 'failed-as-intended', excerpt: 'assertion failed' }
const clean = { verdict: 'clean', findings: [], red_checks: [red], head_sha: sha('c') }
const imp = { severity: 'important', file: 'a.rs', issue: 'x', fix: 'y' }
const minor = { severity: 'minor', file: 'a.rs', issue: 'nit', fix: 'z' }
const found = (...f) => ({ ...clean, verdict: 'findings', findings: f })
const done = { status: 'done', commits: ['c1'], added_tests: true, gate_summary: 'PASS' }
const PASSED = { summary: 'gate (full) at abc\nPASS  clean\nPASS  docker\nGATE PASSED' }
const FAILED = { summary: 'gate (full) at abc\nFAIL  docker\nGATE FAILED', failures: 'x' }

// script: label-prefix -> responses consumed in order, the last one repeating.
// The longest matching prefix wins, so 'review T1' overrides 'review'.
async function run(script, args = ARGS) {
  const calls = []
  const prompts = {}
  const queues = Object.fromEntries(Object.entries(script).map(([k, v]) => [k, [...v]]))
  const agent = async (prompt, opts) => {
    calls.push(opts.label)
    prompts[opts.label] = prompt
    const key = Object.keys(queues).filter((k) => opts.label.startsWith(k)).sort((a, b) => b.length - a.length)[0]
    assert.ok(key, `unscripted agent ${opts.label}`)
    const q = queues[key]
    return q.length > 1 ? q.shift() : q[0]
  }
  const parallel = async (thunks) => Promise.all(thunks.map((t) => t().catch(() => null)))
  const result = await body(args, agent, parallel, null, () => {}, () => {}, {}, null)
  return { result, calls, prompts }
}

const base = {
  'parse plan': [{ tasks: [{ number: 1, title: 'one' }, { number: 2, title: 'two' }], excluded: [] }],
  implement: [done],
  review: [clean],
  fix: [done],
  trace: [{ ...clean, red_checks: [] }],
  'branch review': [{ ...clean, red_checks: [] }],
  ledger: [{ head_sha: sha('d') }],
  gate: [PASSED],
  'close ledger': [{ head_sha: sha('e') }],
}
const count = (calls, p) => calls.filter((c) => c.startsWith(p)).length
const tests = {}

tests['happy path: ready, one review per task, no fixes'] = async () => {
  const { result, calls } = await run(base)
  assert.equal(result.status, 'ready')
  assert.deepEqual(result.tasks_done.map((t) => t.rounds), [1, 1])
  assert.equal(count(calls, 'fix'), 0)
  assert.equal(result.head, sha('e'))
  assert.equal(calls.at(-1), 'close ledger')
}

tests['task ranges chain from args.head through each final review'] = async () => {
  const { result, prompts } = await run({ ...base, 'review T1': [{ ...clean, head_sha: sha('1') }], 'review T2': [{ ...clean, head_sha: sha('2') }] })
  assert.equal(result.tasks_done[0].from, sha('b'))
  assert.equal(result.tasks_done[1].from, sha('1'))
  assert.match(prompts['implement T2'], new RegExp(`starts at commit ${sha('1')}`))
  assert.match(prompts['review T2 r1'], new RegExp(`${sha('1')}\\.\\.HEAD`))
}

tests['important finding -> one fix -> clean'] = async () => {
  const { result, calls } = await run({ ...base, 'review T1': [found(imp), clean] })
  assert.equal(result.status, 'ready')
  assert.equal(result.tasks_done[0].rounds, 2)
  assert.equal(count(calls, 'fix T1'), 1)
}

tests['persistent finding -> blocked after exactly 5 fixes, resume points at the task'] = async () => {
  const { result, calls } = await run({ ...base, 'review T1': [found(imp)] })
  assert.equal(result.status, 'blocked')
  assert.match(result.blocked.stage, /after 5 fix rounds/)
  assert.equal(count(calls, 'fix T1'), 5)
  assert.equal(count(calls, 'review T1'), 6)
  assert.equal(count(calls, 'implement T2'), 0, 'must not start task 2')
  assert.deepEqual(result.blocked.resume, { startAt: 1, head: sha('b') })
}

tests['minors only: one fix pass, then minors do not loop'] = async () => {
  const { result, calls } = await run({ ...base, 'review T1': [found(minor), found(minor)] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix T1'), 1)
  assert.equal(result.tasks_done[0].minors_left, 1)
}

tests['a red check that passed becomes a finding the reviewer did not raise'] = async () => {
  const passedRed = { ...clean, red_checks: [{ ...red, result: 'passed', excerpt: 'test ok' }] }
  const { result, calls, prompts } = await run({ ...base, 'review T1': [passedRed, clean] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix T1'), 1)
  assert.match(prompts['fix T1 r1'], /red check passed/)
}

tests['a positive control beside a test that failed as intended is not a finding'] = async () => {
  const control = { ...red, test: 'control', result: 'control', excerpt: 'passes by design' }
  const { result, calls } = await run({ ...base, 'review T1': [{ ...clean, red_checks: [red, control] }] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix T1'), 0)
}

tests['a control with nothing failing as intended in its commit is a finding'] = async () => {
  const lone = { ...red, commit: 'other', test: 'control', result: 'control', excerpt: 'passes' }
  const { calls, prompts } = await run({ ...base, 'review T1': [{ ...clean, red_checks: [red, lone] }, clean] })
  assert.equal(count(calls, 'fix T1'), 1)
  assert.match(prompts['fix T1 r1'], /red check control at other/)
}

tests['a later test shown red against the pre-fix code is not a finding'] = async () => {
  const late = { ...red, commit: 'late', result: 'red-before-fix', excerpt: 'fails with its diff on the pre-fix commit' }
  const { result, calls } = await run({ ...base, 'review T1': [{ ...clean, red_checks: [late] }] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix T1'), 0)
}

tests['a regression guard shown red by a named break is not a finding'] = async () => {
  const guard = { ...red, result: 'guard', excerpt: 'fails when confirm\'s is_success guard is removed: left Up right Unknown' }
  const { result, calls } = await run({ ...base, 'review T1': [{ ...clean, red_checks: [guard] }] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix T1'), 0)
}

tests['reviewer skips red checks: asked again once, then blocked'] = async () => {
  const noRed = { ...clean, red_checks: [] }
  const once = await run({ ...base, 'review T1': [noRed, clean] })
  assert.equal(once.result.status, 'ready')
  assert.match(once.prompts['review T1 r2'], /returned no red_checks/)
  const twice = await run({ ...base, 'review T1': [noRed] })
  assert.equal(twice.result.status, 'blocked')
  assert.match(twice.result.blocked.detail, /no red checks/)
}

tests['no tests added: empty red checks are fine'] = async () => {
  const { result } = await run({ ...base, implement: [{ ...done, added_tests: false }], review: [{ ...clean, red_checks: [] }] })
  assert.equal(result.status, 'ready')
}

tests['reviewer returns no usable head_sha -> blocked'] = async () => {
  const { result } = await run({ ...base, 'review T1': [{ ...clean, head_sha: 'HEAD' }] })
  assert.equal(result.status, 'blocked')
  assert.match(result.blocked.detail, /head_sha/)
}

tests['implementer blocked -> blocked, nothing after'] = async () => {
  const { result, calls } = await run({ ...base, 'implement T1': [{ status: 'blocked', commits: [], added_tests: false, gate_summary: '', blocker: 'need ruling' }] })
  assert.equal(result.status, 'blocked')
  assert.equal(result.blocked.detail, 'need ruling')
  assert.equal(count(calls, 'review'), 0)
}

tests['fixer blocked -> blocked with findings'] = async () => {
  const { result } = await run({ ...base, 'review T1': [found(imp)], 'fix T1': [{ status: 'blocked', commits: [], added_tests: false, gate_summary: '', blocker: 'spec gap' }] })
  assert.equal(result.status, 'blocked')
  assert.equal(result.blocked.findings.length, 1)
}

tests['reviewer dies -> blocked'] = async () => {
  const { result } = await run({ ...base, 'review T2': [null] })
  assert.equal(result.status, 'blocked')
  assert.equal(result.tasks_done.length, 1)
}

tests['parser drops, repeats or reorders a task -> blocked'] = async () => {
  for (const tasks of [[3, 1, 1], [1, 3], [2, 1]]) {
    const { result } = await run({ ...base, 'parse plan': [{ tasks: tasks.map((n) => ({ number: n, title: 't' })), excluded: [] }] })
    assert.equal(result.status, 'blocked', `tasks ${tasks}`)
  }
}

tests['excluded verification task at the end is allowed'] = async () => {
  const { result } = await run({ ...base, 'parse plan': [{ tasks: [{ number: 1, title: 'a' }, { number: 2, title: 'b' }], excluded: [{ number: 3, reason: 'final verification' }] }] })
  assert.equal(result.status, 'ready')
}

tests['parser dies -> blocked'] = async () => {
  const { result } = await run({ ...base, 'parse plan': [null] })
  assert.equal(result.status, 'blocked')
}

tests['branch trace finding -> fix -> clean; round 2 red-checks the fix range'] = async () => {
  const { result, calls, prompts } = await run({ ...base, trace: [found({ ...imp, severity: 'critical' }), { ...clean, red_checks: [] }] })
  assert.equal(result.status, 'ready')
  assert.equal(result.branch_review_rounds, 2)
  assert.equal(count(calls, 'fix branch'), 1)
  assert.doesNotMatch(prompts['branch review p1r1'], /Red check:/)
  assert.match(prompts['branch review p1r2'], new RegExp(`Red check: for EVERY commit in ${sha('c')}\\.\\.HEAD`))
}

tests['branch minors only in round 1: one fix pass'] = async () => {
  const { result, calls } = await run({ ...base, trace: [found(minor), { ...found(minor), red_checks: [] }] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix branch'), 1)
  assert.equal(result.minors_left.length, 1)
}

tests['branch findings persist -> blocked after 5 fixes, no gate'] = async () => {
  const { result, calls } = await run({ ...base, 'branch review': [found(imp)] })
  assert.equal(result.status, 'blocked')
  assert.equal(count(calls, 'fix branch'), 5)
  assert.equal(count(calls, 'gate'), 0)
}

tests['branch reviewer dies -> blocked'] = async () => {
  const { result } = await run({ ...base, trace: [null] })
  assert.equal(result.status, 'blocked')
  assert.deepEqual(result.blocked.resume, { startPhase: 'branch' })
}

tests['ledger commit after branch review dies -> blocked'] = async () => {
  const { result } = await run({ ...base, ledger: [null] })
  assert.equal(result.status, 'blocked')
}

tests['gate fix sends the branch back through review, then gate again'] = async () => {
  const { result, calls, prompts } = await run({ ...base, gate: [FAILED, PASSED] })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'fix gate'), 1)
  assert.equal(count(calls, 'trace p2'), 1, 'second review pass')
  assert.equal(count(calls, 'gate p2'), 1, 'second gate pass')
  assert.match(prompts['branch review p2r1'], new RegExp(`Red check: for EVERY commit in ${sha('d')}\\.\\.HEAD`))
}

tests['gate that keeps needing fixes -> blocked after 3 passes'] = async () => {
  const q = []
  for (let i = 0; i < 3; i++) q.push(FAILED, PASSED)
  const { result } = await run({ ...base, gate: q })
  assert.equal(result.status, 'blocked')
  assert.match(result.blocked.stage, /after 3 review passes/)
}

tests['gate never passes -> blocked after 5 fixes'] = async () => {
  const { result, calls } = await run({ ...base, gate: [FAILED] })
  assert.equal(result.status, 'blocked')
  assert.equal(count(calls, 'fix gate'), 5)
}

tests['gate agent claims a pass the summary does not show -> not a pass'] = async () => {
  const skipped = { summary: 'gate (full) at abc\nSKIP  docker\nGATE PASSED WITH SKIPS: docker' }
  const quick = { summary: 'gate (quick) at abc\nGATE PASSED' }
  for (const g of [skipped, quick, { summary: 'all good', passed: true }]) {
    const { calls } = await run({ ...base, gate: [g, PASSED] })
    assert.equal(count(calls, 'fix gate'), 1, g.summary)
  }
}

tests['gate agent dies -> blocked, no fixer chasing a phantom failure'] = async () => {
  const { result, calls } = await run({ ...base, gate: [null] })
  assert.equal(result.status, 'blocked')
  assert.equal(count(calls, 'fix gate'), 0)
}

tests['close ledger dies -> blocked'] = async () => {
  const { result } = await run({ ...base, 'close ledger': [null] })
  assert.equal(result.status, 'blocked')
}

tests['startAt skips earlier tasks and starts at args.head'] = async () => {
  const { result, calls, prompts } = await run(base, { ...ARGS, startAt: 2, head: sha('9') })
  assert.equal(result.status, 'ready')
  assert.equal(count(calls, 'implement T1'), 0)
  assert.match(prompts['implement T2'], new RegExp(`starts at commit ${sha('9')}`))
}

tests['startPhase branch skips tasks; startPhase gate skips review'] = async () => {
  const b = await run(base, { ...ARGS, startPhase: 'branch' })
  assert.equal(b.result.status, 'ready')
  assert.equal(count(b.calls, 'implement'), 0)
  assert.equal(count(b.calls, 'trace'), 1)
  const g = await run(base, { ...ARGS, startPhase: 'gate' })
  assert.equal(g.result.status, 'ready')
  assert.equal(count(g.calls, 'trace'), 0)
  assert.equal(count(g.calls, 'gate'), 1)
}

tests['ruling reaches every prompt of the resumed run'] = async () => {
  const { prompts } = await run(base, { ...ARGS, startPhase: 'branch', ruling: 'RULING-XYZ' })
  for (const [label, p] of Object.entries(prompts)) assert.match(p, /RULING-XYZ/, label)
}

tests['missing or bad args throw'] = async () => {
  await assert.rejects(run(base, { ...ARGS, head: undefined }), /missing args.head/)
  await assert.rejects(run(base, { ...ARGS, startPhase: 'merge' }), /bad startPhase/)
  const { result } = await run(base, { ...ARGS, head: 'main' })
  assert.equal(result.status, 'blocked')
}

let failed = 0
for (const [name, fn] of Object.entries(tests)) {
  try { await fn(); console.log('ok  ', name) } catch (e) { failed++; console.log('FAIL', name, '\n     ', e.message) }
}
console.log(failed ? `${failed} of ${Object.keys(tests).length} failed` : `all ${Object.keys(tests).length} passed`)
process.exit(failed ? 1 : 0)
