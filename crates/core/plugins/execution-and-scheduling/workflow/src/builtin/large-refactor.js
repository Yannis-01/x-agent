export const meta = {
  name: 'large-refactor',
  description:
    'Coordinate a large refactor through planning, parallel implementation, inspection, command verification, repair, and a final gate.',
  patterns: ['fan-out-and-synthesize', 'adversarial-verification'],
  phases: [
    { title: 'Plan', detail: 'Define safe implementation slices and checks' },
    { title: 'Implement', detail: 'Run independent edits in parallel' },
    { title: 'Verify', detail: 'Inspect structure and run command checks' },
    { title: 'Repair', detail: 'Fix findings from verification when needed' },
    { title: 'Final Gate', detail: 'Synthesize readiness from all results' },
  ],
}

  const cwd = (args && args.cwd) || '.'

  phase('Plan')
  log('Preparing large refactor workflow')
  const refactorRequest =
    typeof args === 'string' && args.trim().length > 0
      ? args.trim()
      : args !== null &&
          typeof args === 'object' &&
          typeof args.request === 'string' &&
          args.request.trim().length > 0
        ? args.request.trim()
        : args !== null &&
            typeof args === 'object' &&
            typeof args.task === 'string' &&
            args.task.trim().length > 0
          ? args.task.trim()
          : args !== null &&
              typeof args === 'object' &&
              typeof args.goal === 'string' &&
              args.goal.trim().length > 0
            ? args.goal.trim()
            : 'the requested refactor'

  const CONTRACT =
    'Repository path: ' +
    cwd +
    '\nUser request: ' +
    refactorRequest +
    '\nOwned scope: only the files and modules needed for the requested refactor.\npublic exports / public behavior: preserve existing external contracts unless the user request explicitly changes them.\nBehavior-preservation rules: keep behavior compatible, avoid unrelated rewrites, and report any intentional behavior changes.\nFile boundaries: split work into file-bounded or module-bounded slices that can be reviewed independently.\nTest command expectations: identify and run relevant tests, typecheck, build, or lint commands where command verification is allowed.\nHandoff format: return concise summaries, changed files, verification evidence, findings, and repair recommendations.'

  const INSPECTION_CONTRACT =
    'Repository path: ' +
    cwd +
    '\nUser request: ' +
    refactorRequest +
    '\nOwned scope: only the files and modules needed for the requested refactor.\npublic exports / public behavior: preserve existing external contracts unless the user request explicitly changes them.\nBehavior-preservation rules: keep behavior compatible, avoid unrelated rewrites, and report any intentional behavior changes.\nFile boundaries: split work into file-bounded or module-bounded slices that can be reviewed independently.\nHandoff format: return concise summaries, changed files, verification evidence, findings, and repair recommendations.'

  const PLAN_SCHEMA = {
    type: 'object',
    properties: {
      tasks: { type: 'array', items: { type: 'string' } },
      inspectionFocus: { type: 'array', items: { type: 'string' } },
      verificationCommands: { type: 'array', items: { type: 'string' } },
      repairGuidance: { type: 'array', items: { type: 'string' } },
    },
    required: [
      'tasks',
      'inspectionFocus',
      'verificationCommands',
      'repairGuidance',
    ],
    additionalProperties: false,
  }

  const IMPLEMENT_SCHEMA = {
    type: 'object',
    properties: {
      summary: { type: 'string' },
      changedFiles: { type: 'array', items: { type: 'string' } },
      verification: { type: 'array', items: { type: 'string' } },
      concerns: { type: 'array', items: { type: 'string' } },
    },
    required: ['summary'],
    additionalProperties: true,
  }

  const VERIFY_SCHEMA = {
    type: 'object',
    properties: {
      status: { type: 'string' },
      needsRepair: { type: 'boolean' },
      commands: { type: 'array', items: { type: 'object' } },
      findings: { type: 'array', items: { type: 'object' } },
      summary: { type: 'string' },
    },
    required: ['status', 'needsRepair', 'findings'],
    additionalProperties: true,
  }

  const COMMAND_VERIFY_SCHEMA = {
    type: 'object',
    properties: VERIFY_SCHEMA.properties,
    required: ['status', 'needsRepair', 'commands', 'findings'],
    additionalProperties: true,
  }

  const FINAL_GATE_SCHEMA = {
    type: 'object',
    properties: {
      status: { type: 'string' },
      ready: { type: 'boolean' },
      needsRepair: { type: 'boolean' },
      commands: {
        type: 'array',
        items: {
          type: 'object',
          properties: {
            command: { type: 'string' },
            exitStatus: { type: 'number' },
            summary: { type: 'string' },
          },
          required: ['command', 'exitStatus'],
          additionalProperties: true,
        },
      },
      summary: { type: 'string' },
    },
    required: ['status', 'ready', 'needsRepair', 'commands', 'summary'],
    additionalProperties: true,
  }

  const plan = await agent(
    CONTRACT +
      '\nCreate a structured plan for this large refactor. Split only independent implementation work into tasks, list source/documentation/test-structure inspection focus areas, list command verification steps, and include repair guidance for follow-up fixes.',
    {
      label: 'planner',
      isolation: 'readonly',
      schema: PLAN_SCHEMA,
    },
  )

  function normalizeWorkflowPlanStrings(value) {
    if (!Array.isArray(value)) {
      return []
    }

    return value
      .filter(item => typeof item === 'string')
      .map(item => item.trim())
      .filter(item => item.length > 0)
  }

  function serializeWorkflowValue(value) {
    try {
      return JSON.stringify(value, null, 2)
    } catch {
      return String(value)
    }
  }

  function workflowTextHasRepairSignal(value) {
    const text = String(value).trim().toLowerCase()
    if (text.length === 0) {
      return false
    }

    const normalizedText = text.replace(/[\s-]+/g, '_')
    if (
      normalizedText.includes('needs_repair') ||
      normalizedText.includes('requires_repair') ||
      normalizedText.includes('repair_required') ||
      normalizedText.includes('repair_needed')
    ) {
      return true
    }

    const textWithoutNegatedFailures = text
      .replace(/\b(no|zero)\s+failed(?:\s+tests?)?\b/g, '')
      .replace(/\b0\s+failed(?:\s+tests?)?\b/g, '')
      .replace(/\b(no|zero)\s+failures?\b/g, '')
      .replace(/\b0\s+failures?\b/g, '')
      .replace(/\bwithout\s+failures?\b/g, '')
      .replace(/\bfailure-free\b/g, '')

    if (
      /\bfailed\b/.test(textWithoutNegatedFailures) ||
      /\bfailure\b/.test(textWithoutNegatedFailures)
    ) {
      return true
    }

    const textWithoutNegatedErrors = text
      .replace(/\b(no|zero)\s+errors?\b/g, '')
      .replace(/\b0\s+errors?\b/g, '')
      .replace(/\bwithout\s+errors?\b/g, '')
      .replace(/\berror-free\b/g, '')

    return /\berrors?\b/.test(textWithoutNegatedErrors)
  }

  function normalizeWorkflowStatus(value) {
    return String(value).trim().toLowerCase().replace(/[\s-]+/g, '_')
  }

  function workflowStatusNeedsRepair(value) {
    if (typeof value !== 'string') {
      return false
    }

    const status = normalizeWorkflowStatus(value)
    return (
      [
        'fail',
        'failed',
        'failure',
        'error',
        'errored',
        'needs_repair',
        'requires_repair',
        'repair_required',
        'not_ready',
        'blocked',
        'blocking',
      ].includes(status)
    )
  }

  function workflowSeverityNeedsRepair(value) {
    if (typeof value !== 'string') {
      return false
    }

    const status = normalizeWorkflowStatus(value)
    return [
      'major',
      'blocking',
      'blocker',
      'critical',
      'high',
      'severe',
      'error',
      'fail',
      'failed',
      'failure',
      'needs_repair',
      'requires_repair',
      'repair_required',
    ].includes(status)
  }

  function workflowExitCodeNeedsRepair(value) {
    if (typeof value === 'number') {
      return value !== 0
    }

    if (typeof value === 'string' && /^-?\d+$/.test(value.trim())) {
      return Number(value.trim()) !== 0
    }

    return false
  }

  function workflowCommandNeedsRepair(value) {
    if (typeof value === 'string') {
      return workflowTextHasRepairSignal(value)
    }

    if (value === null || value === undefined || typeof value !== 'object') {
      return false
    }

    if (value.needsRepair === true || value.requiresRepair === true) {
      return true
    }

    if (value.success === false) {
      return true
    }

    if (
      workflowExitCodeNeedsRepair(value.exitCode) ||
      workflowExitCodeNeedsRepair(value.exitStatus) ||
      workflowExitCodeNeedsRepair(value.code) ||
      workflowExitCodeNeedsRepair(value.statusCode)
    ) {
      return true
    }

    return [
      value.status,
      value.verdict,
      value.decision,
    ].some(item => workflowStatusNeedsRepair(item))
  }

  function workflowCommandHasHardFailure(value) {
    if (value === null || value === undefined || typeof value !== 'object') {
      return false
    }

    if (value.success === false) {
      return true
    }

    return (
      workflowExitCodeNeedsRepair(value.exitCode) ||
      workflowExitCodeNeedsRepair(value.exitStatus) ||
      workflowExitCodeNeedsRepair(value.code) ||
      workflowExitCodeNeedsRepair(value.statusCode)
    )
  }

  function workflowFindingNeedsRepair(value) {
    if (typeof value === 'string') {
      return workflowTextHasRepairSignal(value)
    }

    if (value === null || value === undefined || typeof value !== 'object') {
      return false
    }

    if (value.needsRepair === true || value.requiresRepair === true) {
      return true
    }

    if (
      [
        value.severity,
        value.status,
        value.verdict,
        value.decision,
      ].some(item => workflowSeverityNeedsRepair(item))
    ) {
      return true
    }

    const findingText = [
      value.detail,
      value.message,
      value.summary,
      value.title,
      value.text,
    ]
      .filter(item => typeof item === 'string')
      .join('\n')

    return findingText.length > 0 && workflowTextHasRepairSignal(findingText)
  }

  function workflowArrayHasRepairFinding(value) {
    return (
      Array.isArray(value) &&
      value.some(item => workflowFindingNeedsRepair(item))
    )
  }

  function workflowVerificationHasHardCommandFailure(value) {
    return (
      value !== null &&
      value !== undefined &&
      typeof value === 'object' &&
      Array.isArray(value.commands) &&
      value.commands.some(command => workflowCommandHasHardFailure(command))
    )
  }

  function workflowVerificationNeedsRepair(value) {
    if (value === null || value === undefined) {
      return false
    }

    if (typeof value === 'string') {
      return workflowTextHasRepairSignal(value)
    }

    if (typeof value !== 'object') {
      return false
    }

    if (value.needsRepair === true || value.requiresRepair === true) {
      return true
    }

    if (
      [
        value.status,
        value.verdict,
        value.decision,
      ].some(item => workflowStatusNeedsRepair(item))
    ) {
      return true
    }

    if (
      Array.isArray(value.commands) &&
      value.commands.some(command => workflowCommandNeedsRepair(command))
    ) {
      return true
    }

    return (
      workflowArrayHasRepairFinding(value.findings) ||
      workflowArrayHasRepairFinding(value.issues) ||
      workflowArrayHasRepairFinding(value.failures) ||
      workflowArrayHasRepairFinding(value.errors)
    )
  }

  const tasks = normalizeWorkflowPlanStrings(plan?.tasks)
  const inspectionFocus = normalizeWorkflowPlanStrings(plan?.inspectionFocus)
  const verificationCommands = normalizeWorkflowPlanStrings(
    plan?.verificationCommands,
  )
  const repairGuidance = normalizeWorkflowPlanStrings(plan?.repairGuidance)

  if (tasks.length === 0) {
    throw new Error(
      'large-refactor workflow requires plan.tasks to contain at least one task',
    )
  }

  phase('Implement')
  const implementationTasks = tasks.slice(0, 4)
  if (implementationTasks.length < tasks.length) {
    log(
      'large-refactor implementation coverage: running ' +
        implementationTasks.length +
        ' of ' +
        tasks.length +
        ' planned tasks; skipped ' +
        (tasks.length - implementationTasks.length) +
        ' lower-priority tasks in this run.',
    )
  }
  const implementationResults = await parallel(
    implementationTasks.map((task, index) => () =>
      agent(
        CONTRACT +
          '\nImplement this independent large-refactor slice in a worktree. Stay within the owned scope and file boundaries.\nSlice:\n' +
          task +
          '\nAll planned slices:\n' +
          serializeWorkflowValue(tasks) +
          '\nRepair guidance to keep in mind:\n' +
          (repairGuidance.length > 0
            ? repairGuidance.join('\n')
            : 'No extra repair guidance was provided.'),
        {
          label: 'impl-' + (index + 1),
          isolation: 'worktree',
          schema: IMPLEMENT_SCHEMA,
        },
      ),
    ),
  )
  const implementationNullCount = implementationResults.filter(
    result => result === null,
  ).length
  log(
    'large-refactor implementation null branch count: ' +
      implementationNullCount +
      ' of ' +
      implementationResults.length,
  )

  phase('Verify')
  const inspectionVerification = await agent(
    INSPECTION_CONTRACT +
      '\nPerform inspection verifier review only for this large refactor. Review source code shape, documentation impact, tests structure, public API boundaries, behavior-preservation, and integration risks. Do not run commands. Return whether repairs are needed and list concrete findings.\nInspection focus:\n' +
      (inspectionFocus.length > 0
        ? inspectionFocus.join('\n')
        : 'Inspect source boundaries, documentation impact, and test structure.') +
      '\nImplementation results:\n' +
      serializeWorkflowValue(implementationResults),
    {
      label: 'verify:inspection',
      isolation: 'readonly',
      schema: VERIFY_SCHEMA,
    },
  )

  const commandVerificationPrompt =
    verificationCommands.length > 0
      ? 'Run these test, build, typecheck, and lint verification commands as the command verifier for the large refactor. Summarize each command, exit status, and any repair findings. Do not edit files.\nCommands:\n' +
        verificationCommands.join('\n')
      : 'Run the relevant test, build, typecheck, and lint commands as the command verifier for the large refactor. Summarize each command, exit status, and any repair findings. Do not edit files.'

  const commandVerification = await agent(
    CONTRACT +
      '\n' +
      commandVerificationPrompt +
      '\nImplementation results:\n' +
      serializeWorkflowValue(implementationResults),
    {
      label: 'verify:commands',
      isolation: 'shared',
      disallowedTools: ['Write', 'Edit', 'MultiEdit', 'apply_patch'],
      schema: COMMAND_VERIFY_SCHEMA,
    },
  )

  let repairResult = null
  const shouldRepair =
    workflowVerificationNeedsRepair(inspectionVerification) ||
    workflowVerificationNeedsRepair(commandVerification)

  if (shouldRepair) {
    phase('Repair')
    repairResult = await agent(
      CONTRACT +
        '\nRepair the large refactor based only on concrete verification findings. Use a worktree, keep the original request in scope, and focus only on the reported issues. Do not re-plan, simplify, merge, delete, or reorder approved implementation slices. Do not change the approved scope, acceptance criteria, or public behavior contract. For every change, state which verification finding it fixes; leave unrelated recommendations as follow-up notes only.\nImplementation summary:\n' +
        serializeWorkflowValue(implementationResults) +
        '\nInspection findings:\n' +
        serializeWorkflowValue(inspectionVerification) +
        '\nCommand verification findings:\n' +
        serializeWorkflowValue(commandVerification) +
        '\nRepair guidance:\n' +
        (repairGuidance.length > 0
          ? repairGuidance.join('\n')
          : 'Repair the concrete verification findings without broadening scope.'),
      {
        label: 'repair',
        isolation: 'worktree',
      },
    )
  } else {
    log('large-refactor verification found no repair-triggering findings.')
  }

  phase('Final Gate')
  return await agent(
    CONTRACT +
      '\nFinal gate for this large refactor. Run final/global validation commands for the complete refactor, record command strings and exit status for each command, and decide whether the refactor is ready. Do not edit files. This is an evidence summary only: compare the approved plan, implementation results, inspection verification, command verification, and repair result against the original request and acceptance criteria. Do not create a new simplified plan, do not rewrite or replace the approved plan, and do not present follow-up recommendations as completed work. Put any suggested plan changes only under follow-up recommendations.\nApproved plan:\n' +
      serializeWorkflowValue({
        tasks,
        inspectionFocus,
        verificationCommands,
        repairGuidance,
      }) +
      '\nImplementation results:\n' +
      serializeWorkflowValue(implementationResults) +
      '\nInspection verification:\n' +
      serializeWorkflowValue(inspectionVerification) +
      '\nCommand verification:\n' +
      serializeWorkflowValue(commandVerification) +
      '\nRepair result:\n' +
      (repairResult === null
        ? 'No repair phase was run.'
        : serializeWorkflowValue(repairResult)) +
      '\nFinal/global validation command candidates:\n' +
      (verificationCommands.length > 0
        ? verificationCommands.join('\n')
        : 'Run the relevant final test, build, typecheck, and lint commands for this repository.'),
    {
      label: 'final-gate',
      isolation: 'shared',
      disallowedTools: ['Write', 'Edit', 'MultiEdit', 'apply_patch'],
      schema: FINAL_GATE_SCHEMA,
    },
  )
