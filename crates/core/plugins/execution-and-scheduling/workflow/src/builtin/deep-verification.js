export const meta = {
  name: 'deep-verification',
  description:
    'Adversarially verify a change or claim: establish scope, gather independent evidence, attack the claim, repair confirmed defects, then give a final verdict.',
  phases: [
    { title: 'Scope', detail: 'Define the claim, acceptance criteria and evidence plan' },
    { title: 'Evidence', detail: 'Collect independent evidence in parallel' },
    { title: 'Adversarial Review', detail: 'Try to falsify the claim from several angles' },
    { title: 'Repair', detail: 'Fix confirmed defects when needed' },
    { title: 'Verdict', detail: 'Weigh evidence and report readiness' },
  ],
}

const target =
  (args && args.target) ||
  (typeof args === 'string' && args.trim().length > 0 ? args.trim() : '.')
const claim =
  (args && args.claim) ||
  'the requested change is correct, complete and does not regress existing behavior'

log(`deep-verification target: ${target}`)

phase('Scope')
const scope = await agent(
  `You are scoping a deep verification. Target: ${target}. Claim to verify: ${claim}. ` +
    `Return the observable acceptance criteria, the risky areas, and the concrete evidence that would confirm or falsify the claim.`,
  {
    description: 'scope verification',
    schema: {
      type: 'object',
      properties: {
        criteria: { type: 'array', items: { type: 'string' } },
        risks: { type: 'array', items: { type: 'string' } },
        evidencePlan: { type: 'array', items: { type: 'string' } },
      },
      required: ['criteria', 'risks', 'evidencePlan'],
    },
  },
)
const scopeText = JSON.stringify(scope)

phase('Evidence')
const evidence = await parallel([
  () =>
    agent(
      `Collect code-level evidence for target ${target} and claim "${claim}". Scope:\n${scopeText}\n` +
        `Read the relevant code and report concrete facts with file locations. Do not edit files.`,
      { description: 'code evidence' },
    ),
  () =>
    agent(
      `Collect test-level evidence for target ${target} and claim "${claim}". Scope:\n${scopeText}\n` +
        `Inspect existing tests and run only read-only checks you consider relevant; report coverage gaps and failures. Do not edit files.`,
      { description: 'test evidence' },
    ),
  () =>
    agent(
      `Collect behavioral evidence for target ${target} and claim "${claim}". Scope:\n${scopeText}\n` +
        `Look for edge cases, invariants, concurrency or lifecycle behavior that could contradict the claim. Do not edit files.`,
      { description: 'behavioral evidence' },
    ),
])

phase('Adversarial Review')
const attacks = await parallel([
  () =>
    agent(
      `Adversarial reviewer 1: try to falsify "${claim}" for ${target}. Evidence:\n${JSON.stringify(evidence)}\n` +
        `Report only concrete counterexamples or missing evidence.`,
      { description: 'falsify: counterexamples' },
    ),
  () =>
    agent(
      `Adversarial reviewer 2: try to falsify "${claim}" for ${target}. Evidence:\n${JSON.stringify(evidence)}\n` +
        `Focus on hidden regressions, wrong assumptions and unverified claims.`,
      { description: 'falsify: regressions' },
    ),
])

const scopeRisks = (scope && Array.isArray(scope.risks) ? scope.risks : []).map(String)
const findings = attacks.filter(Boolean).join('\n\n')
const needsRepair =
  findings.length > 0 ||
  evidence.some((item) => item === null) ||
  scopeRisks.length === 0

let repair = null
if (needsRepair) {
  phase('Repair')
  repair = await agent(
    `Repair only the concrete findings from this verification. Target: ${target}; claim: "${claim}". ` +
      `Findings:\n${findings || '(no reviewer output; investigate the missing evidence)'}\n` +
      `Keep the scope, do not broaden the change, and state which finding each edit addresses.`,
    { description: 'repair verified findings' },
  )
} else {
  log('deep-verification found no repair-triggering findings')
}

phase('Verdict')
const verdict = await agent(
  `Final verdict for target ${target} and claim "${claim}". ` +
    `Scope:\n${scopeText}\nEvidence:\n${JSON.stringify(evidence)}\n` +
    `Adversarial findings:\n${findings || '(none)'}\nRepair:\n${repair || '(not needed)'}\n` +
    `Decide whether the claim is supported. Return a verdict plus remaining risks and unverified areas.`,
  {
    description: 'final verdict',
    schema: {
      type: 'object',
      properties: {
        verdict: { type: 'string' },
        supported: { type: 'boolean' },
        remainingRisks: { type: 'array', items: { type: 'string' } },
        summary: { type: 'string' },
      },
      required: ['verdict', 'supported', 'remainingRisks', 'summary'],
    },
  },
)

return { target, claim, scope, evidence, findings, repair, verdict }
