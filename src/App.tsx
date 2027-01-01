import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import CleanupWorkflow from "./CleanupWorkflow";
import TransferWorkflow from "./TransferWorkflow";

type RootKind = "s4" | "usb";
type WorkflowTab = "transfer" | "cleanup";

type SavedPlanSummary = {
  id: string;
  status: string | null;
  created_at_unix_ms: number | null;
  s4_root: string | null;
  usb_root: string | null;
  internal_storage_folder: string | null;
  external_storage_folder: string | null;
  total_bytes: number;
  file_count: number;
  committed_file_count: number;
  failed_step_count: number;
  affected_project_count: number;
  backup_paths: string[];
  errors: string[];
  load_error: string | null;
};

export default function App() {
  const [s4Root, setS4Root] = useState("");
  const [usbRoot, setUsbRoot] = useState("");
  const [internalFolder, setInternalFolder] = useState("02_USER");
  const [externalFolder, setExternalFolder] = useState("03_USB_DRIVE");
  const [message, setMessage] = useState("Choose the S-4 device folder and a USB drive folder to begin.");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [ready, setReady] = useState(false);
  const [savedPlans, setSavedPlans] = useState<SavedPlanSummary[]>([]);
  const [savedPlansError, setSavedPlansError] = useState("");
  const [savedPlansMessage, setSavedPlansMessage] = useState("");
  const [removingPlanId, setRemovingPlanId] = useState<string | null>(null);
  const [recoveryPlan, setRecoveryPlan] = useState<SavedPlanSummary | null>(null);
  const [activePlanId, setActivePlanId] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<WorkflowTab>("transfer");
  const [workflowBusy, setWorkflowBusy] = useState(false);

  useEffect(() => {
    void refreshSavedPlans();
  }, []);

  async function refreshSavedPlans() {
    setSavedPlansError("");
    try {
      setSavedPlans(await invoke<SavedPlanSummary[]>("list_transfer_plans"));
    } catch (listError) {
      setSavedPlansError(String(listError));
    }
  }

  function openSavedPlan(plan: SavedPlanSummary) {
    if (!plan.s4_root || !plan.usb_root || !plan.internal_storage_folder || !plan.external_storage_folder) return;
    setS4Root(plan.s4_root);
    setUsbRoot(plan.usb_root);
    setInternalFolder(plan.internal_storage_folder);
    setExternalFolder(plan.external_storage_folder);
    setRecoveryPlan(plan);
    setActivePlanId(plan.id);
    setActiveTab("transfer");
    setReady(true);
    setError("");
  }

  function closeRecovery() {
    setRecoveryPlan(null);
    setActivePlanId(null);
    setActiveTab("transfer");
    setReady(false);
    void refreshSavedPlans();
  }

  function handlePlanChange(planId: string | null) {
    setActivePlanId(planId);
    void refreshSavedPlans();
  }

  function switchWorkflow(tab: WorkflowTab) {
    const isAvailable = tab === "transfer" ? ready : Boolean(s4Root);
    if (!isAvailable || workflowBusy || recoveryPlan !== null || tab === activeTab) return;
    setActivePlanId(null);
    setActiveTab(tab);
  }

  async function removeSavedPlan(plan: SavedPlanSummary) {
    if (activePlanId === plan.id || removingPlanId !== null) return;
    if (!window.confirm(`Remove saved plan ${plan.id}? Its project backups will be retained.`)) return;

    setRemovingPlanId(plan.id);
    setSavedPlansMessage("");
    setSavedPlansError("");
    try {
      await invoke("remove_transfer_plan", { planId: plan.id });
      await refreshSavedPlans();
      setSavedPlansMessage("Saved plan removed. Its project backups were retained.");
    } catch (removeError) {
      setSavedPlansError(String(removeError));
    } finally {
      setRemovingPlanId(null);
    }
  }

  async function chooseRoot(kind: RootKind) {
    setBusy(true);
    setError("");
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: kind === "s4" ? "Select S-4 device root" : "Select USB drive root",
      });
      if (typeof selected !== "string") return;

      setReady(false);
      if (kind === "s4") setS4Root("");
      else setUsbRoot("");
      const command = kind === "s4" ? "validate_s4_root" : "validate_usb_root";
      const validatedPath = await invoke<string>(command, { path: selected });
      if (kind === "s4") setS4Root(validatedPath);
      else setUsbRoot(validatedPath);
      setMessage(kind === "s4" ? "S-4 folder validated." : "USB folder is writable.");
    } catch (validationError) {
      setError(String(validationError));
    } finally {
      setBusy(false);
    }
  }

  async function validateConfiguration() {
    setBusy(true);
    setReady(false);
    setError("");
    try {
      await invoke("validate_storage_folder_name", { value: internalFolder });
      await invoke("validate_storage_folder_name", { value: externalFolder });
      if (!s4Root || !usbRoot) {
        throw new Error("Select and validate both roots before continuing.");
      }
      await invoke("validate_transfer_roots", { s4Root, usbRoot });
      setMessage("Configuration validated. Choose a destination and scan SAMPLES below.");
      setActiveTab("transfer");
      setReady(true);
    } catch (validationError) {
      setError(String(validationError));
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="app-shell">
      <header className="app-header">
        <div className="brand-mark" aria-hidden="true">S4</div>
        <div>
          <p className="eyebrow">TORSO S-4 · SAMPLE WORKFLOW</p>
          <h1>S4SampleManager</h1>
          <p className="intro">Move selected samples to USB and keep project references in sync.</p>
        </div>
      </header>

      <section className="setup-card" aria-labelledby="roots-heading">
        <div className="section-heading">
          <span className="step-number">01</span>
          <div>
            <h2 id="roots-heading">Choose your storage roots</h2>
            <p>These are folders visible to your computer; SSM does not mount or eject drives.</p>
          </div>
        </div>

        <div className="root-grid">
          <RootPicker
            label="S-4 device root"
            hint="Must contain SAMPLES and PROJECTS folders."
            path={s4Root}
            busy={busy || ready || recoveryPlan !== null}
            onChoose={() => chooseRoot("s4")}
          />
          <RootPicker
            label="USB drive root"
            hint="Select the drive itself; destination folders come later."
            path={usbRoot}
            busy={busy || ready || recoveryPlan !== null}
            onChoose={() => chooseRoot("usb")}
          />
        </div>
      </section>

      <section className="setup-card" aria-labelledby="namespace-heading">
        <div className="section-heading">
          <span className="step-number">02</span>
          <div>
            <h2 id="namespace-heading">S-4 logical storage folders</h2>
            <p>These names are used inside project.json files, not as computer mount paths.</p>
          </div>
        </div>

        <div className="folder-grid">
          <label className="field-label">
            Internal storage folder
            <input value={internalFolder} disabled={ready || recoveryPlan !== null} onChange={(event) => { setInternalFolder(event.target.value); setReady(false); }} />
            <span>Default: 02_USER</span>
          </label>
          <label className="field-label">
            External USB folder
            <input value={externalFolder} disabled={ready || recoveryPlan !== null} onChange={(event) => { setExternalFolder(event.target.value); setReady(false); }} />
            <span>Default: 03_USB_DRIVE</span>
          </label>
        </div>
      </section>

      <footer className="actions">
        <div className={`status ${error ? "status-error" : ""}`} role="status" aria-live="polite">
          {error || message}
        </div>
        <button className="primary-button" onClick={validateConfiguration} disabled={busy || ready || recoveryPlan !== null}>
          {busy ? "Validating…" : "Validate setup"}
          <span aria-hidden="true">→</span>
        </button>
      </footer>

      {!recoveryPlan && (
        <nav className="workflow-tabs" role="tablist" aria-label="Sample workflows">
          <button
            id="transfer-tab"
            className={`workflow-tab ${activeTab === "transfer" ? "workflow-tab-active" : ""}`}
            role="tab"
            aria-selected={activeTab === "transfer"}
            aria-controls="active-workflow"
            onClick={() => switchWorkflow("transfer")}
            disabled={!ready || workflowBusy}
            title={ready ? undefined : "Validate the S-4 and USB roots to open a workflow."}
          >
            Transfer samples
          </button>
          <button
            id="cleanup-tab"
            className={`workflow-tab ${activeTab === "cleanup" ? "workflow-tab-active" : ""}`}
            role="tab"
            aria-selected={activeTab === "cleanup"}
            aria-controls="active-workflow"
            onClick={() => switchWorkflow("cleanup")}
            disabled={!s4Root || workflowBusy}
            title={s4Root ? undefined : "Select a valid S-4 root to scan its projects and samples."}
          >
            Unused samples cleanup
          </button>
        </nav>
      )}

      {(ready || (activeTab === "cleanup" && Boolean(s4Root))) && (
        <div id="active-workflow" role="tabpanel" aria-labelledby={recoveryPlan ? undefined : `${activeTab}-tab`}>
          {recoveryPlan || activeTab === "transfer" ? (
            <TransferWorkflow
              s4Root={s4Root}
              usbRoot={usbRoot}
              internalStorageFolder={internalFolder}
              externalStorageFolder={externalFolder}
              initialPlanId={recoveryPlan?.id}
              onPlanChange={handlePlanChange}
              onWorkflowBusyChange={setWorkflowBusy}
              onExit={recoveryPlan ? closeRecovery : () => { setActivePlanId(null); setReady(false); }}
            />
          ) : (
            <CleanupWorkflow
              s4Root={s4Root}
              usbRoot={usbRoot}
              internalStorageFolder={internalFolder}
              externalStorageFolder={externalFolder}
              onWorkflowBusyChange={setWorkflowBusy}
            />
          )}
        </div>
      )}

      <section className="setup-card saved-plans" aria-labelledby="saved-plans-heading">
        <div className="section-heading">
          <span className="step-number">↻</span>
          <div>
            <h2 id="saved-plans-heading">Saved plans and recovery</h2>
            <p>Reopen an interrupted, failed, or completed operation to inspect its stages and backups.</p>
          </div>
          <button className="secondary-button" onClick={refreshSavedPlans}>Refresh</button>
        </div>
        {savedPlansError && <p className="status-error" role="alert">{savedPlansError}</p>}
        {savedPlansMessage && <p className="saved-plan-message" role="status">{savedPlansMessage}</p>}
        {savedPlans.length === 0 && !savedPlansError ? (
          <p className="empty-state">No saved transfer plans yet.</p>
        ) : (
          <div className="saved-plan-list">
            {savedPlans.map((plan) => (
              <article className="saved-plan" key={plan.id}>
                <div className="saved-plan-heading">
                  <div>
                    <strong>{plan.id}</strong>
                    <span>{plan.status ? plan.status.replace(/_/g, " ") : "unavailable"}</span>
                  </div>
                  {plan.created_at_unix_ms !== null && <small>{new Date(plan.created_at_unix_ms).toLocaleString()}</small>}
                </div>
                {plan.load_error ? (
                  <p className="status-error">{plan.load_error}</p>
                ) : (
                  <>
                    <p>{plan.committed_file_count} / {plan.file_count} files verified · {plan.affected_project_count} projects · {formatBytes(plan.total_bytes)} · {plan.failed_step_count} failed steps</p>
                    {plan.s4_root && <code className="saved-plan-path">S-4: {plan.s4_root}</code>}
                    {plan.usb_root && <code className="saved-plan-path">USB: {plan.usb_root}</code>}
                    {plan.backup_paths.map((path) => <code className="saved-plan-path" key={path}>Backup: {path}</code>)}
                    {plan.errors.slice(-2).map((item, index) => <p className="status-error" key={`${index}-${item}`}>{item}</p>)}
                  </>
                )}
                <div className="saved-plan-actions">
                  <button
                    className="secondary-button"
                    onClick={() => openSavedPlan(plan)}
                    disabled={Boolean(plan.load_error) || activePlanId === plan.id}
                  >
                    {activePlanId === plan.id ? "Currently open" : "Open recovery"}
                  </button>
                  <button
                    className="secondary-button saved-plan-remove"
                    onClick={() => void removeSavedPlan(plan)}
                    disabled={activePlanId === plan.id || removingPlanId !== null}
                  >
                    {removingPlanId === plan.id ? "Removing…" : "Remove plan"}
                  </button>
                </div>
              </article>
            ))}
          </div>
        )}
      </section>
    </main>
  );
}

type RootPickerProps = {
  label: string;
  hint: string;
  path: string;
  busy: boolean;
  onChoose: () => void;
};

function RootPicker({ label, hint, path, busy, onChoose }: RootPickerProps) {
  return (
    <div className="root-picker">
      <div className="root-picker-heading">
        <span className={`root-indicator ${path ? "root-indicator-ready" : ""}`} aria-hidden="true" />
        <strong>{label}</strong>
      </div>
      <p>{hint}</p>
      <div className="path-display" title={path || undefined}>
        {path || "No folder selected"}
      </div>
      <button className="secondary-button" onClick={onChoose} disabled={busy}>Browse folders</button>
    </div>
  );
}

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unitIndex = 0;
  while (value >= 1024 && unitIndex < units.length - 1) {
    value /= 1024;
    unitIndex += 1;
  }
  return `${value.toFixed(1)} ${units[unitIndex]}`;
}