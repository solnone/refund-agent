import {
  authHeaders,
  escapeHtml,
  fetchJson,
  formatMoney,
  generateIdempotencyKey,
  out,
  renderDecisionButtons,
  riskBadge,
  withButtonBusy,
} from "./api.js";
import { closeCaseDetail } from "./case_detail.js";
import { createModalController } from "./dialog.js";
import {
  bindPagerControls,
  createPagerState,
  loadPaginatedTable,
  renderEmptyRow,
  resetPager,
} from "./pagination.js";
import {
  canDecideTask,
  canReadApprovals,
  getActiveDetailTaskId,
  getJwtToken,
} from "./state.js";

const approvalsPager = createPagerState();
let pendingDecision = null;

export function initApprovalsPagination() {
  bindPagerControls("approvals", approvalsPager, loadApprovals);
}

export function resetApprovalsView() {
  resetPager("approvals", approvalsPager);
  renderEmptyRow(document.getElementById("approvalRows"), 6, "已登出，請重新登入");
}

export async function loadApprovals() {
  await loadPaginatedTable({
    tbodyId: "approvalRows",
    colspan: 6,
    prefix: "approvals",
    pager: approvalsPager,
    seqChannel: "approvals",
    canLoad: canReadApprovals,
    buildUrl: ({ fetchLimit, offset }) => `/api/v1/approvals?limit=${fetchLimit}&offset=${offset}`,
    errorText: "載入待審核任務失敗",
    emptyText: "目前無待審核任務",
    renderRows: ({ tbody, rows, role }) => {
      tbody.innerHTML = rows
        .map((t) => {
          const rawTaskId = String(t.id ?? "");
          const rawCaseId = String(t.case_id ?? "");
          const taskId = escapeHtml(rawTaskId);
          const caseId = escapeHtml(rawCaseId);
          const caseShortId = escapeHtml(rawCaseId.slice(0, 8));
          const caseNo = escapeHtml(t.case_no || rawCaseId.slice(0, 8));
          const customer = escapeHtml(t.customer_line_id || "—");
          const reason = escapeHtml(t.reason || "—");
          const reqRole = escapeHtml(t.required_role);
          const statusCls = t.status === "ESCALATED" ? "status-escalated" : "status-pending";
          const attCount = Number(t.attachment_count ?? 0);
          const allowAct = canDecideTask(role, t.required_role);
          const actionHtml = allowAct
            ? renderDecisionButtons(rawTaskId)
            : `<span class="muted">唯讀 / 需 ${reqRole}</span>`;
          return `
      <tr>
        <td>
          <div><strong>${caseNo}</strong></div>
          <div class="muted">${customer} · <code>${caseShortId}</code></div>
        </td>
        <td>
          <div>${escapeHtml(formatMoney(t.requested_minor, t.currency))}</div>
          <div class="mt-4">${riskBadge(t.risk_level)}</div>
        </td>
        <td><div class="reason" title="${reason}">${reason}</div></td>
        <td>
          <div>${reqRole} · <span class="${statusCls}">${escapeHtml(t.status)}</span></div>
          <div class="muted">${escapeHtml(t.sla_due_at)}</div>
        </td>
        <td>
          <div><span class="badge">${attCount} 張</span></div>
          <div class="mt-4"><button type="button" class="secondary" data-action="inspect" data-case-id="${caseId}" data-task-id="${taskId}" data-required-role="${reqRole}">檢視詳情</button></div>
        </td>
        <td><div class="row">${actionHtml}</div></td>
      </tr>`;
        })
        .join("");
    },
  });
}

function getDecisionDialogEls() {
  return {
    dialog: document.getElementById("decisionDialog"),
    form: document.getElementById("decisionForm"),
    actionEl: document.getElementById("decisionDialogAction"),
    taskEl: document.getElementById("decisionDialogTaskId"),
    noteEl: document.getElementById("decisionNoteInput"),
    errorEl: document.getElementById("decisionDialogError"),
    cancelBtn: document.getElementById("cancelDecisionBtn"),
    submitBtn: document.getElementById("confirmDecisionBtn"),
  };
}

function resetDecisionDialogState() {
  const { noteEl, errorEl } = getDecisionDialogEls();
  pendingDecision = null;
  if (noteEl) noteEl.value = "";
  if (errorEl) errorEl.textContent = "";
}

const decisionModal = createModalController({
  dialogId: "decisionDialog",
  cancelBtnId: "cancelDecisionBtn",
  onReset: resetDecisionDialogState,
  onSetup: (dialog) => {
    const { form, noteEl, errorEl, submitBtn } = getDecisionDialogEls();
    if (!form || !noteEl) return;
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (!pendingDecision) {
        dialog.close("cancel");
        return;
      }
      const { taskId, decision, idemKey } = pendingDecision;
      const note = noteEl.value.trim();
      if (note.length > 500) {
        if (errorEl) errorEl.textContent = "決策備註不可超過 500 字元";
        return;
      }
      await withButtonBusy(submitBtn, async () => {
        const { ok, data } = await fetchJson(
          `/api/v1/approvals/${encodeURIComponent(taskId)}/decision`,
          {
            method: "POST",
            headers: authHeaders({
              "Content-Type": "application/json",
              "Idempotency-Key": idemKey,
            }),
            body: JSON.stringify({ decision, note: note || null }),
          }
        );
        out(data);
        if (ok) {
          dialog.close("submitted");
          if (getActiveDetailTaskId() === taskId) {
            closeCaseDetail();
          }
          await loadApprovals();
        } else if (errorEl) {
          errorEl.textContent = "送出決策失敗，請查看下方執行結果";
        }
      });
    });
  },
});

export function closeDecisionDialog() {
  decisionModal.close();
}

export function initDecisionDialog() {
  decisionModal.init();
}

export function openDecisionDialog(taskId, decision) {
  const { actionEl, taskEl, noteEl, errorEl } = getDecisionDialogEls();
  if (!noteEl) return;
  pendingDecision = {
    taskId,
    decision,
    idemKey: generateIdempotencyKey(`decision-${decision}`),
  };
  if (actionEl) actionEl.textContent = decision;
  if (taskEl) taskEl.textContent = taskId;
  noteEl.value = "";
  if (errorEl) errorEl.textContent = "";
  decisionModal.open(noteEl);
}

export async function verifyAudit() {
  const maxWindows = 20;
  let afterId = 0;
  let totalChecked = 0;
  let lastCheckedId = null;
  let hasMore = false;
  let cursorStalled = false;

  for (let i = 0; i < maxWindows; i += 1) {
    if (!getJwtToken()) return;
    const { ok, data } = await fetchJson(`/api/v1/audit-logs/verify?after_id=${afterId}`, {
      headers: authHeaders(),
    });
    if (!getJwtToken()) return;
    if (!ok || !data || data.valid !== true) {
      out(data);
      return;
    }
    totalChecked += Number(data.checked_entries || 0);
    lastCheckedId = data.last_checked_id ?? lastCheckedId;
    hasMore = Boolean(data.has_more);
    if (!hasMore) {
      break;
    }
    if (!data.last_checked_id || data.last_checked_id <= afterId) {
      cursorStalled = true;
      break;
    }
    afterId = data.last_checked_id;
  }

  let note = "已完成全鏈驗證。";
  if (cursorStalled) {
    note = "驗證游標未前進，已提前停止；請檢查稽核紀錄排序。";
  } else if (hasMore) {
    note = "已驗證前 20 個視窗；仍有較新紀錄未驗證，請續查。";
  }

  out({
    valid: true,
    checked_entries: totalChecked,
    last_checked_id: lastCheckedId,
    has_more: hasMore,
    note,
  });
}
