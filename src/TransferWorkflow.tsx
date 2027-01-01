import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

type SampleTreeNode = {
  name: string;
  path: string;
  is_directory: boolean;
  size_bytes: number;
  children: SampleTreeNode[];
};

type SampleMapping = {
  source: string;
  destination: string;
  old_reference: string;
  new_reference: string;
};

type PlannedSample = {
  mapping: SampleMapping;
  requested_destination: string;
  size_bytes: number;
  collision_reason: string | null;
  collision_resolution: "skip" | "rename" | null;
  copy_status: "pending" | "copying" | "committed" | "skipped" | "failed";
  sha256: string | null;
  error: string | null;
  deletion_status: "not_eligible" | "pending" | "deleting" | "deleted" | "failed";
  deletion_error: string | null;
};

type ProjectUpdatePreview = {
  project_relative_path: string;
  replacements: { old_path: string; new_path: string; occurrences: number }[];
  status: "pending" | "updating" | "updated" | "failed";
  backup_path: string | null;
  error: string | null;
};

type TransferPlan = {
  id: string;
  status: string;
  destination_folder: string;
  files: PlannedSample[];
  project_updates: ProjectUpdatePreview[];
  total_bytes: number;
  errors: string[];
  deleted_empty_folders: string[];
  empty_folder_errors: string[];
};

type TransferProgress = {
  plan_id: string;
  stage: string;
  current_item: string;
  completed_items: number;
  total_items: number;
  error: string | null;
};

type TransferWorkflowProps = {
  s4Root: string;
  usbRoot: string;
  internalStorageFolder: string;
  externalStorageFolder: string;
  initialPlanId?: string;
  onPlanChange: (planId: string | null) => void;
  onWorkflowBusyChange: (busy: boolean) => void;
  onExit?: () => void;
};

export default function TransferWorkflow({
  s4Root,
  usbRoot,
  internalStorageFolder,
  externalStorageFolder,
  initialPlanId,
  onPlanChange,
  onWorkflowBusyChange,
  onExit,
}: TransferWorkflowProps) {
  const [tree, setTree] = useState<SampleTreeNode[] | null>(null);
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(new Set());
  const [destinationFolder, setDestinationFolder] = useState<string | null>(null);
  const [plan, setPlan] = useState<TransferPlan | null>(null);
  const [reviewExpanded, setReviewExpanded] = useState(true);
  const [mappingsExpanded, setMappingsExpanded] = useState(true);
  const [projectsExpanded, setProjectsExpanded] = useState(true);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("Choose a destination and scan samples to prepare a review.");
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState<TransferProgress | null>(null);
  const [deletionReviewOpen, setDeletionReviewOpen] = useState(false);
  const [removeEmptyFolders, setRemoveEmptyFolders] = useState(true);

  useEffect(() => {
    onWorkflowBusyChange(busy);
  }, [busy, onWorkflowBusyChange]);

  useEffect(() => {
    if (!initialPlanId) return;
    let active = true;
    setBusy(true);
    setError("");
    setPlan(null);
    invoke<TransferPlan>("get_transfer_plan", { planId: initialPlanId })
      .then((savedPlan) => {
        if (!active) return;
        setPlan(savedPlan);
        setDestinationFolder(savedPlan.destination_folder);
        setMessage("Saved plan reopened. Review its stage states before resuming.");
      })
      .catch((loadError) => {
        if (active) setError(String(loadError));
      })
      .finally(() => {
        if (active) setBusy(false);
      });
    return () => { active = false; };
  }, [initialPlanId]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<TransferProgress>("transfer-progress", ({ payload }) => {
      if (payload.plan_id === plan?.id) setProgress(payload);
    }).then((stopListening) => {
      if (cancelled) stopListening();
      else unlisten = stopListening;
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [plan?.id]);

  async function chooseDestination() {
    setBusy(true);
    setError("");
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        defaultPath: usbRoot,
        title: "Select a destination folder on the USB drive",
      });
      if (typeof selected !== "string") return;
      setDestinationFolder(null);
      setPlan(null);
      onPlanChange(null);
      const relative = await invoke<string>("validate_usb_destination", {
        usbRoot,
        selectedPath: selected,
      });
      setDestinationFolder(relative);
      setMessage(relative ? `Destination: ${relative}` : "Destination: USB root");
    } catch (destinationError) {
      setError(String(destinationError));
    } finally {
      setBusy(false);
    }
  }

  async function scanSamples() {
    setBusy(true);
    setError("");
    setTree(null);
    setSelectedPaths(new Set());
    setPlan(null);
    onPlanChange(null);
    try {
      const entries = await invoke<SampleTreeNode[]>("scan_sample_tree", { s4Root });
      setTree(entries);
      setSelectedPaths(new Set());
      setPlan(null);
      setMessage(`Scanned ${entries.length} top-level entries in SAMPLES.`);
    } catch (scanError) {
      setError(String(scanError));
    } finally {
      setBusy(false);
    }
  }

  function toggleSelection(node: SampleTreeNode) {
    setSelectedPaths((current) => {
      const next = new Set(current);
      if (next.has(node.path)) {
        next.delete(node.path);
        for (const path of next) {
          if (path.startsWith(`${node.path}/`)) next.delete(path);
        }
      } else {
        for (const path of next) {
          if (path.startsWith(`${node.path}/`)) next.delete(path);
        }
        next.add(node.path);
      }
      return next;
    });
    setPlan(null);
    onPlanChange(null);
  }

  async function createPlan() {
    if (destinationFolder === null) {
      setError("Choose a destination folder on the USB drive first.");
      return;
    }
    if (selectedPaths.size === 0) {
      setError("Select at least one sample file or folder.");
      return;
    }

    setBusy(true);
    setError("");
    try {
      const nextPlan = await invoke<TransferPlan>("create_transfer_plan", {
        s4Root,
        usbRoot,
        destinationFolder,
        selectedPaths: [...selectedPaths],
        internalStorageFolder,
        externalStorageFolder,
      });
      setPlan(nextPlan);
      onPlanChange(nextPlan.id);
      setMessage("Draft plan saved. Review every destination and project reference before approval.");
    } catch (planError) {
      setError(String(planError));
    } finally {
      setBusy(false);
    }
  }

  async function resolveCollision(entryIndex: number, resolution: "skip" | "rename") {
    if (!plan) return;
    setBusy(true);
    setError("");
    try {
      const updated = await invoke<TransferPlan>("resolve_plan_collision", {
        planId: plan.id,
        entryIndex,
        resolution,
      });
      setPlan(updated);
      onPlanChange(updated.id);
    } catch (collisionError) {
      setError(String(collisionError));
    } finally {
      setBusy(false);
    }
  }

  async function approvePlan() {
    if (!plan) return;
    setBusy(true);
    setError("");
    try {
      const approved = await invoke<TransferPlan>("approve_transfer_plan", { planId: plan.id });
      setPlan(approved);
      onPlanChange(approved.id);
      setMessage("Plan approved and saved. No files have been copied or removed.");
    } catch (approvalError) {
      setError(String(approvalError));
    } finally {
      setBusy(false);
    }
  }

  async function executeCopies() {
    if (!plan) return;
    setBusy(true);
    setError("");
    setProgress(null);
    try {
      const updated = await invoke<TransferPlan>("execute_copy_plan", { planId: plan.id });
      setPlan(updated);
      onPlanChange(updated.id);
      setMessage(updated.status === "copies_verified"
        ? "All selected samples were verified and committed. Project updates are ready."
        : "Copy stopped. Review the failed item and retry when it is safe.");
    } catch (copyError) {
      setError(String(copyError));
    } finally {
      setBusy(false);
    }
  }

  async function executeProjectUpdates() {
    if (!plan) return;
    setBusy(true);
    setError("");
    setProgress({
      plan_id: plan.id,
      stage: "projects",
      current_item: "Preparing project updates…",
      completed_items: 0,
      total_items: plan.project_updates.length,
      error: null,
    });
    try {
      const updated = await invoke<TransferPlan>("execute_project_updates", { planId: plan.id });
      setPlan(updated);
      onPlanChange(updated.id);
      setMessage(updated.status === "ready_for_deletion"
        ? "Project references and backups are complete. Source deletion still requires a separate confirmation stage."
        : "Project update stopped. Review the failed project and retry when it is safe.");
    } catch (updateError) {
      setError(String(updateError));
    } finally {
      setBusy(false);
    }
  }

  async function executeSourceDeletion() {
    if (!plan) return;
    setBusy(true);
    setError("");
    setProgress({
      plan_id: plan.id,
      stage: "deletion",
      current_item: "Verifying copied samples before deleting sources…",
      completed_items: 0,
      total_items: plan.files.filter((file) => file.deletion_status !== "not_eligible").length,
      error: null,
    });
    try {
      const updated = await invoke<TransferPlan>("execute_source_deletion", {
        planId: plan.id,
        removeEmptyFolders,
      });
      setPlan(updated);
      onPlanChange(updated.id);
      setDeletionReviewOpen(false);
      setMessage(updated.status === "completed"
        ? `Confirmed source deletion completed${removeEmptyFolders ? `; ${updated.deleted_empty_folders.length} empty folder${updated.deleted_empty_folders.length === 1 ? "" : "s"} removed` : ""}. USB copies and project backups remain in place.`
        : "Source deletion stopped. Review the saved per-file outcome before retrying.");
    } catch (deletionError) {
      setError(String(deletionError));
    } finally {
      setBusy(false);
    }
  }

  const unresolvedCollisions = plan?.files.some(
    (file) => file.collision_reason !== null && file.collision_resolution === null,
  ) ?? false;
  const activeFileCount = plan?.files.filter((file) => file.collision_resolution !== "skip").length ?? 0;

  return (
    <section className="setup-card workflow-card" aria-labelledby="samples-heading">
      <div className="section-heading">
        <span className="step-number">03</span>
        <div>
          <h2 id="samples-heading">Select samples and review the plan</h2>
          <p>Folders expand to their files. Review is non-destructive; approval only saves the plan.</p>
        </div>
        {!initialPlanId && onExit && (
          <button className="secondary-button" onClick={onExit} disabled={busy}>Edit setup</button>
        )}
      </div>

      {initialPlanId && onExit && (
        <div className="recovery-banner">
          Reopened a saved plan. Its recorded roots and logical folders are used for recovery.
          <button className="secondary-button" onClick={onExit}>Exit recovery view</button>
        </div>
      )}

      {!initialPlanId && <>
      <div className="destination-row">
        <div>
          <strong>USB destination (can be USB drive root also)</strong>
          <p>{destinationFolder === null ? "No destination folder selected" : destinationFolder || "USB root"}</p>
        </div>
        <button className="secondary-button" onClick={chooseDestination} disabled={busy}>Choose folder</button>
      </div>

      <div className="sample-toolbar">
        <strong>Samples on S-4</strong>
        <button className="secondary-button" onClick={scanSamples} disabled={busy}>Scan SAMPLES</button>
      </div>

      {tree && (
        <div className="sample-tree" role="tree" aria-label="S-4 samples">
          {tree.length === 0 ? <p className="empty-state">The SAMPLES folder is empty.</p> : tree.map((node) => (
            <SampleNodeView
              key={node.path}
              node={node}
              selectedPaths={selectedPaths}
              onToggle={toggleSelection}
            />
          ))}
        </div>
      )}

      {tree && (
        <div className="plan-actions">
          <span>{selectedPaths.size} selected item{selectedPaths.size === 1 ? "" : "s"}</span>
          <button className="primary-button" onClick={createPlan} disabled={busy || selectedPaths.size === 0}>
            Build transfer review <span aria-hidden="true">→</span>
          </button>
        </div>
      )}
      </>}

      {plan && (
        <div className="plan-review" aria-labelledby="review-heading">
          <div className="review-heading">
            <div>
              <p className="eyebrow">PERSISTED PLAN · {plan.id}</p>
              <h3 id="review-heading">Transfer review</h3>
            </div>
            <div className="review-heading-actions">
              <span className={`plan-status plan-status-${plan.status}`}>{plan.status.replace(/_/g, " ")}</span>
              <button
                className="review-toggle"
                type="button"
                aria-controls="transfer-review-content"
                aria-expanded={reviewExpanded}
                onClick={() => setReviewExpanded((isExpanded) => !isExpanded)}
              >
                {reviewExpanded ? "Collapse review" : "Expand review"}
                <span aria-hidden="true">{reviewExpanded ? "▾" : "▸"}</span>
              </button>
            </div>
          </div>

          <div id="transfer-review-content" className="review-content" hidden={!reviewExpanded}>
          <div className="review-stats">
            <div><strong>{activeFileCount}</strong><span>files included</span></div>
            <div><strong>{formatBytes(plan.total_bytes)}</strong><span>transfer total</span></div>
            <div><strong>{plan.project_updates.length}</strong><span>projects affected</span></div>
          </div>

          <h4 className="review-section-heading">
            <button
              className="review-section-toggle"
              type="button"
              aria-controls="transfer-mapping-list"
              aria-expanded={mappingsExpanded}
              onClick={() => setMappingsExpanded((isExpanded) => !isExpanded)}
            >
              <span>Source to destination mappings</span>
              <span aria-hidden="true">{mappingsExpanded ? "▾" : "▸"}</span>
            </button>
          </h4>
          <div id="transfer-mapping-list" className="mapping-list review-list" hidden={!mappingsExpanded}>
            {plan.files.map((file, index) => (
              <div className="mapping-row" key={`${file.mapping.source}-${index}`}>
                <div className="mapping-paths">
                  <code>{file.mapping.source}</code>
                  <span aria-hidden="true">→</span>
                  <code>{file.mapping.destination}</code>
                  <small>{formatBytes(file.size_bytes)}</small>
                </div>
                {file.collision_reason && (
                  <div className="collision-panel">
                    <p>{file.collision_reason}</p>
                    {plan.status === "draft" ? (
                      <>
                        <button className="secondary-button" onClick={() => resolveCollision(index, "skip")} disabled={busy}>
                          Skip this file
                        </button>
                        <button className="secondary-button" onClick={() => resolveCollision(index, "rename")} disabled={busy}>
                          Keep both (rename)
                        </button>
                        {file.collision_resolution && <span>Resolution: {file.collision_resolution}</span>}
                      </>
                    ) : (
                      <span>Resolution: {file.collision_resolution ?? "unresolved"}</span>
                    )}
                  </div>
                )}
                {file.collision_resolution === "skip" && <p className="skip-note">This file will not be copied or have its project references changed.</p>}
                <div className="file-stage-status">
                  <span>Copy: {file.copy_status}</span>
                  {file.sha256 && <code>SHA-256 {file.sha256}</code>}
                  {file.error && <p className="status-error">{file.error}</p>}
                  {file.deletion_status !== "not_eligible" && <span>Source: {file.deletion_status}</span>}
                  {file.deletion_error && <p className="status-error">{file.deletion_error}</p>}
                </div>
              </div>
            ))}
          </div>

          {plan.project_updates.length === 0 ? (
            <>
              <h4 className="review-section-heading">Affected project references</h4>
              <p className="empty-state">No project references match the selected internal samples.</p>
            </>
          ) : (
            <>
              <h4 className="review-section-heading">
                <button
                  className="review-section-toggle"
                  type="button"
                  aria-controls="transfer-project-list"
                  aria-expanded={projectsExpanded}
                  onClick={() => setProjectsExpanded((isExpanded) => !isExpanded)}
                >
                  <span>Affected project references</span>
                  <span aria-hidden="true">{projectsExpanded ? "▾" : "▸"}</span>
                </button>
              </h4>
              <div id="transfer-project-list" className="project-list review-list" hidden={!projectsExpanded}>
                {plan.project_updates.map((project) => (
                  <article className="project-impact" key={project.project_relative_path}>
                    <div className="project-heading">
                      <strong>{project.project_relative_path}</strong>
                      <span className={`plan-status project-status-${project.status}`}>{project.status}</span>
                    </div>
                    {project.replacements.map((replacement) => (
                      <div className="reference-change" key={replacement.old_path}>
                        <code>{replacement.old_path}</code>
                        <span aria-hidden="true">→</span>
                        <code>{replacement.new_path}</code>
                        <small>{replacement.occurrences} occurrence{replacement.occurrences === 1 ? "" : "s"}</small>
                      </div>
                    ))}
                    {project.backup_path && <small className="backup-location">Backup: {project.backup_path}</small>}
                    {project.error && <p className="status-error">{project.error}</p>}
                  </article>
                ))}
              </div>
            </>
          )}

          <div className="approval-row">
            {plan.status === "draft" && (
              <button
                className="primary-button"
                onClick={approvePlan}
                disabled={busy || unresolvedCollisions}
              >
                Approve and save plan <span aria-hidden="true">→</span>
              </button>
            )}
            {plan.status === "approved" && <span className="approved-note">Plan saved. No file operations have started.</span>}
            {["approved", "copy_failed", "copying"].includes(plan.status) && (
              <button className="primary-button" onClick={executeCopies} disabled={busy}>
                {plan.status === "approved" ? "Copy and verify samples" : "Retry or resume copy"}
                <span aria-hidden="true">→</span>
              </button>
            )}
            {["copies_verified", "project_update_failed", "updating_projects"].includes(plan.status) && (
              <button className="primary-button" onClick={executeProjectUpdates} disabled={busy}>
                {plan.status === "copies_verified" ? "Update project references" : "Retry project updates"}
                <span aria-hidden="true">→</span>
              </button>
            )}
            {plan.status === "ready_for_deletion" && (
              <button
                className="primary-button danger-button"
                onClick={() => setDeletionReviewOpen(true)}
                disabled={busy}
              >
                Review source deletion <span aria-hidden="true">→</span>
              </button>
            )}
            {plan.status === "deleting_sources" && (
              <button
                className="primary-button danger-button"
                onClick={() => setDeletionReviewOpen(true)}
                disabled={busy}
              >
                Review and resume deletion <span aria-hidden="true">→</span>
              </button>
            )}
            {plan.status === "completed" && (
              <span className="approved-note">Confirmed source deletion completed. Project backups remain available.</span>
            )}
          </div>

          {progress && (
            <div className="operation-progress" role="status" aria-live="polite">
              <div className="progress-copy">
                <strong className="progress-stage">{busy && <span className="progress-spinner" aria-hidden="true" />}{progress.stage === "copy" ? "Copy and verification" : progress.stage === "projects" ? "Project updates" : "Source deletion"}</strong>
                <span>{progress.completed_items} / {progress.total_items}</span>
              </div>
              <progress max={Math.max(progress.total_items, 1)} value={progress.completed_items} />
              {progress.current_item && <code>{progress.current_item}</code>}
              {progress.error && <p className="status-error">{progress.error}</p>}
            </div>
          )}
          {plan.errors.length > 0 && (
            <div className="plan-errors" role="status">
              <strong>Recorded operation history</strong>
              <ul>{plan.errors.map((item, index) => <li key={`${index}-${item}`}>{item}</li>)}</ul>
            </div>
          )}

          {deletionReviewOpen && ["ready_for_deletion", "deleting_sources"].includes(plan.status) && (
            <div className="deletion-review" role="dialog" aria-modal="true" aria-labelledby="deletion-review-heading">
              <div className="deletion-review-heading">
                <div>
                  <p className="eyebrow">SEPARATE, IRREVERSIBLE ACTION</p>
                  <h3 id="deletion-review-heading">Review original S-4 sources</h3>
                </div>
                <button className="secondary-button" onClick={() => setDeletionReviewOpen(false)} disabled={busy}>Cancel</button>
              </div>
              <p>These are the only source files eligible for deletion. Their USB copies and affected project updates are verified.</p>
              <ul className="deletion-file-list">
                {plan.files
                  .filter((file) => file.deletion_status !== "not_eligible")
                  .map((file) => (
                    <li key={file.mapping.source}>
                      <code>{file.mapping.source}</code>
                      <span>{formatBytes(file.size_bytes)} · {file.deletion_status}</span>
                    </li>
                  ))}
              </ul>
              <label className="folder-removal-option">
                <input
                  type="checkbox"
                  checked={removeEmptyFolders}
                  onChange={(event) => setRemoveEmptyFolders(event.target.checked)}
                  disabled={busy}
                />
                Remove empty source folders after deletion
              </label>
              <div className="deletion-actions">
                <button className="secondary-button" onClick={() => setDeletionReviewOpen(false)} disabled={busy}>Keep sources</button>
                <button
                  className="primary-button danger-button"
                  onClick={executeSourceDeletion}
                  disabled={busy}
                >
                  {busy ? "Deleting…" : "Delete listed sources"}
                </button>
              </div>
            </div>
          )}
          </div>
        </div>
      )}

      <div className={`status workflow-status ${error ? "status-error" : ""}`} role={error ? "alert" : "status"} aria-live="polite">
        {error || message}
      </div>
    </section>
  );
}

type SampleNodeViewProps = {
  node: SampleTreeNode;
  selectedPaths: Set<string>;
  onToggle: (node: SampleTreeNode) => void;
};

function SampleNodeView({ node, selectedPaths, onToggle }: SampleNodeViewProps) {
  const [expanded, setExpanded] = useState(true);
  const hasChildren = node.is_directory && node.children.length > 0;
  const selectedByParent = [...selectedPaths].some((path) => node.path.startsWith(`${path}/`));
  const checked = selectedPaths.has(node.path) || selectedByParent;
  const input = (
    <input
      type="checkbox"
      checked={checked}
      disabled={selectedByParent}
      onChange={() => onToggle(node)}
      aria-label={`Select ${node.is_directory ? "folder" : "file"} ${node.path}`}
    />
  );

  return (
    <div className={`tree-node ${node.is_directory ? "tree-folder" : "tree-file"}`} role="treeitem" aria-expanded={hasChildren ? expanded : undefined}>
      <div className="tree-node-row">
        {hasChildren ? (
          <button
            className="tree-disclosure"
            type="button"
            aria-label={`${expanded ? "Collapse" : "Expand"} folder ${node.name}`}
            aria-expanded={expanded}
            onClick={() => setExpanded((isExpanded) => !isExpanded)}
          >
            <span aria-hidden="true">{expanded ? "▾" : "▸"}</span>
          </button>
        ) : (
          <span className="tree-disclosure-spacer" aria-hidden="true" />
        )}
        <label>{input}<span>{node.name}</span>{node.is_directory && <small>{formatBytes(node.size_bytes)}</small>}</label>
      </div>
      {hasChildren && (
        <div className="tree-children" role="group" hidden={!expanded}>
          {node.children.map((child) => (
            <SampleNodeView key={child.path} node={child} selectedPaths={selectedPaths} onToggle={onToggle} />
          ))}
        </div>
      )}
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