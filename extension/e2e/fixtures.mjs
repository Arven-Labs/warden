// Invented data for the pretend background (`harness.mjs`). Shapes follow `src/background/popup_protocol.ts` and `src/protocol/messages.ts`;
// nothing here is real: no person, no hub, no key. Names are distinctive on purpose, so a test can wait for them on screen.

const T0 = 1_780_000_000_000;

export const CONVERSA = { id: "c1", title: "Conversa de teste", createdAt: T0, updatedAt: T0 + 60_000, agentId: "geral" };

/** `getStatus` when the panel is connected to a hub with one conversation. */
export const STATUS_CONECTADO = {
  status: { kind: "connected", serverName: "hub-de-teste" },
  approvals: [],
  liveTurns: {},
  history: [
    { role: "user", content: "Olá, Warden", id: "m1" },
    { role: "assistant", content: "Olá! Como posso ajudar?", id: "m2" },
  ],
  savedSettings: { host: "192.168.0.10", port: 7878, deviceName: "navegador", authKey: "", secure: false },
  conversations: [CONVERSA],
  activeConversationId: "c1",
  pendingIds: [],
  agentIds: ["geral", "revisor"],
  agentId: "geral",
  workdir: null,
  threadParent: null,
  channels: { geral: "ch-geral", revisor: "ch-revisor" },
  unreadChannels: [],
};

/** `getStatus` before the first connection: nothing saved. */
export const STATUS_DESCONECTADO = {
  ...STATUS_CONECTADO,
  status: { kind: "disconnected" },
  history: [],
  savedSettings: {},
  conversations: [],
  activeConversationId: null,
  agentIds: [],
  agentId: null,
  channels: {},
};

export const APROVACAO = { approvalId: 7, target: "revisor", action: "run_command", detail: "ls -la /tmp/projeto-de-teste", category: "critical_infra" };

const AGENTE = (id, extra = {}) => ({
  id,
  role: null,
  reportsTo: null,
  canDelegateToAgents: true,
  canManageAgents: false,
  canMessageAgents: true,
  canManageTasks: true,
  canStartTasks: true,
  canCreateWorkers: false,
  canMessageUser: true,
  canChooseModels: false,
  autonomy: 3,
  approvalRequired: [],
  delegationModels: [],
  ...extra,
});

export const TAREFA = {
  id: "t1",
  group: "g1",
  owner: "geral",
  assignee: "revisor",
  objective: "Revisar o PR 12 do projeto de teste",
  channel: "ch-revisor",
  state: "running",
  createdAtMs: T0,
  startedAtMs: T0 + 1000,
  controllable: true,
  pausable: true,
};

/** One answer per request `type` the panel makes, with the shape of its reply. Spread into `handlers` and override what a test needs. */
export const RESPOSTAS_BASE = {
  getStatus: STATUS_CONECTADO,
  watchChannel: { ok: true },
  refreshAgents: { ok: true },
  listSkills: {
    ok: true,
    skills: [{ name: "revisar-pr", description: "Revisa um pull request com a lista da casa", body: "Passo 1: leia o diff.", agents: [], files: [] }],
  },
  listSkillCatalog: {
    ok: true,
    entries: [{ name: "resumir-ata", description: "Resume a ata de uma reunião", body: "Resuma em 5 linhas.", status: "notInstalled" }],
  },
  listHubAgents: {
    ok: true,
    hub: {
      agents: [AGENTE("geral", { role: "Coordenação", canManageAgents: true }), AGENTE("revisor", { role: "Revisão de código", reportsTo: "geral" })],
      modelPolicies: [{ id: "rapido", model: "modelo-rapido", description: "Respostas curtas" }],
      modelIds: ["modelo-rapido", "modelo-raciocinio"],
    },
  },
  listAgentTasks: { ok: true, tasks: [TAREFA] },
  listAgentActivityExtras: { ok: true, usage: null, conversations: [{ agentId: "geral", updatedAt: T0 + 60_000 }] },
  listActivity: {
    ok: true,
    events: [{ id: "e1", atMs: T0 + 5000, kind: "delegated", actor: "geral", target: "revisor", text: "Revisar o PR 12 do projeto de teste", taskId: "t1" }],
  },
  getUsage: { ok: true, usage: null },
  listGrants: { ok: true, grants: [{ conversationId: "c1", agentId: "revisor", covers: "delete_data", lastUsedMs: T0 + 9000 }], ttlDays: 30 },
  listDeviceInvites: { ok: true, invites: [{ name: "notebook-da-ana", createdMs: T0, expiresMs: T0 + 3_600_000 }] },
  listGroupTabs: { ok: true, tabs: [{ tabId: 11, title: "Documentação de exemplo", url: "https://exemplo.test/docs", active: true }] },
  discoverHubs: { ok: true, hubs: [{ host: "192.168.0.10", port: 7878, serverName: "hub-de-teste" }] },
  listDirs: { ok: true, listing: { path: "/home/teste", parent: "/home", dirs: [{ name: "projeto-de-teste", path: "/home/teste/projeto-de-teste" }] } },
  selectConversation: { ok: true },
  selectAgent: { ok: true },
  newConversation: { ok: true },
  openAgentChannel: { ok: true },
};
