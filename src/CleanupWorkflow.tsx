import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type StorageLocation = "internal" | "external";

type UnusedSampleTreeNode = {
  name: string;
  path: string;
  is_directory: boolean;
  size_bytes: number;
  children: UnusedSampleTreeNode[];
};

type UnusedSampleScan = {
  internal_tree: UnusedSampleTreeNode[];
  external_tree: UnusedSampleTreeNode[];
  internal_file_count: number;
  external_file_count: number;
};

type CleanupItem = {
  storage: StorageLocation;
  relative_path: string;
};

type CleanupFailedItem = CleanupItem & { error: string };

type CleanupDeletionResult = {
  deleted_paths: CleanupItem[];
  skipped_referenced_paths: CleanupItem[];
  failed_items: CleanupFailedItem[];
  deleted_empty_folders: CleanupItem[];
  empty_folder_errors: CleanupFailedItem[];
};

type CleanupProgress = {
  stage: string;
  current_item: string;
  completed_items: number;
  total_items: number;
};

type CleanupWorkflowProps = {
  s4Root: string;
  usbRoot: string;
  internalStorageFolder: string;
  externalStorageFolder: string;
  onWorkflowBusyChange: (busy: boolean) => void;
};

type SelectedPaths = Record<StorageLocation, Set<string>>;

export default function CleanupWorkflow({
  s4Root,
  usbRoot,
  internalStorageFolder,
  externalStorageFolder,
  onWorkflowBusyChange,
}: CleanupWorkflowProps) {
  const [scan, setScan] = useState<UnusedSampleScan | null>(null);
  const [selectedPaths, setSelectedPaths] = useState<SelectedPaths>({
    internal: new Set(),
    external: new Set(),
  });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [message, setMessage] = useState("Scan the selected storage locations to review unreferenced WAV and FLAC files.");
  const [progress, setProgress] = useState<CleanupProgress | null>(null);
  const [deletionResult, setDeletionResult] = useState<CleanupDeletionResult | null>(null);
  const [removeEmptyFolders, setRemoveEmptyFolders] = useState(true);

  useEffect(() => {
    onWorkflowBusyChange(busy);
  }, [busy, onWorkflowBusyChange]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listen<CleanupProgress>("cleanup-progress", (event) => setProgress(event.payload))
      .then((stopListening) => {
        if (disposed) stopListening();
        else unlisten = stopListening;
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  async function scanUnusedSamples() {
    setBusy(true);
    setError("");
    setScan(null);
    setProgress(null);
    setDeletionResult(null);
    setSelectedPaths({ internal: new Set(), external: new Set() });
    setMessage(usbRoot ? "Scanning every S-4 project and both audio locations…" : "Scanning every S-4 project and internal audio storage…");
    try {
      const result = await invoke<UnusedSampleScan>("scan_unused_samples", {
        s4Root,
        usbRoot: usbRoot || null,
        internalStorageFolder,
        externalStorageFolder,
      });
      setScan(result);
      setMessage(`Scan complete: ${result.internal_file_count} unused internal file${result.internal_file_count === 1 ? "" : "s"} and ${result.external_file_count} unused USB file${result.external_file_count === 1 ? "" : "s"}.`);
    } catch (scanError) {
      setError(String(scanError));
      setMessage("The unused-sample scan did not complete.");
    } finally {
      setBusy(false);
    }
  }

  async function deleteSelectedSamples() {
    const selections = (["internal", "external"] as const).flatMap((storage) =>
      [...selectedPaths[storage]].map((relative_path) => ({ storage, relative_path })),
    );
    if (selections.length === 0) return;

    setBusy(true);
    setError("");
    setProgress({ stage: "deleting", current_item: "", completed_items: 0, total_items: selectedFileCount });
    setDeletionResult(null);
    setMessage("Rechecking project references and selected files before deletion…");
    try {
      const result = await invoke<CleanupDeletionResult>("delete_unused_samples", {
        s4Root,
        usbRoot: usbRoot || null,
        internalStorageFolder,
        externalStorageFolder,
        selections,
        removeEmptyFolders,
      });
      setDeletionResult(result);
      setScan(null);
      setSelectedPaths({ internal: new Set(), external: new Set() });
      setMessage(`Cleanup finished: ${result.deleted_paths.length} deleted, ${result.skipped_referenced_paths.length} skipped as referenced, ${result.failed_items.length} failed${removeEmptyFolders ? `, ${result.deleted_empty_folders.length} empty folder${result.deleted_empty_folders.length === 1 ? "" : "s"} removed` : ""}.`);
    } catch (deleteError) {
      setError(String(deleteError));
      setMessage("Cleanup deletion did not complete.");
    } finally {
      setBusy(false);
    }
  }

  function toggleNode(storage: StorageLocation, node: UnusedSampleTreeNode) {
    setSelectedPaths((current) => {
      const next = new Set(current[storage]);
      if (hasSelectedAncestor(node.path, next)) return current;

      if (isNodeSelected(node, next)) {
        next.delete(node.path);
        for (const path of next) {
          if (path.startsWith(`${node.path}/`)) next.delete(path);
        }
      } else {
        next.add(node.path);
        for (const path of next) {
          if (path.startsWith(`${node.path}/`)) next.delete(path);
        }
      }
      return { ...current, [storage]: next };
    });
  }

  function toggleAll(storage: StorageLocation, tree: UnusedSampleTreeNode[]) {
    const files = collectFilePaths(tree);
    const allSelected = files.length > 0 && files.every((path) => isPathSelected(path, selectedPaths[storage]));
    setSelectedPaths((current) => ({
      ...current,
      [storage]: allSelected ? new Set() : new Set(files),
    }));
  }

  const selectedFileCount = scan
    ? collectFilePaths(scan.internal_tree).filter((path) => isPathSelected(path, selectedPaths.internal)).length
      + collectFilePaths(scan.external_tree).filter((path) => isPathSelected(path, selectedPaths.external)).length
    : 0;
  return (
    <section className="setup-card workflow-card cleanup-workflow" aria-labelledby="cleanup-heading">
      <div className="section-heading">
        <span className="step-number">03</span>
        <div>
          <h2 id="cleanup-heading">Review unused samples</h2>
          <p>SSM compares WAV and FLAC files with exact sample references in every S-4 project.</p>
        </div>
      </div>

      <div className="cleanup-scan-row">
        <div className="cleanup-namespaces">
          <span>Internal namespace <code>{internalStorageFolder}</code></span>
          <span>USB namespace <code>{externalStorageFolder}</code></span>
        </div>
        <button className="primary-button" onClick={() => void scanUnusedSamples()} disabled={busy}>
          {busy && <span className="progress-spinner" aria-hidden="true" />}
          {busy ? "Scanning…" : scan ? "Scan again" : "Scan unused samples"}
        </button>
      </div>

      {busy && <p className="cleanup-busy status" role="status">Reading project references and building the available sample inventories…</p>}
      {error && <p className="status-error" role="alert">{error}</p>}

      {scan && (
        <div className="cleanup-panels">
          <CleanupTreePanel
            storage="internal"
            title="Internal S-4 storage"
            tree={scan.internal_tree}
            fileCount={scan.internal_file_count}
            selectedPaths={selectedPaths.internal}
            onToggleNode={(node) => toggleNode("internal", node)}
            onToggleAll={() => toggleAll("internal", scan.internal_tree)}
          />
          {usbRoot && (
            <CleanupTreePanel
              storage="external"
              title="Selected USB drive"
              tree={scan.external_tree}
              fileCount={scan.external_file_count}
              selectedPaths={selectedPaths.external}
              onToggleNode={(node) => toggleNode("external", node)}
              onToggleAll={() => toggleAll("external", scan.external_tree)}
            />
          )}
          <p className="cleanup-selection-summary" role="status">
            {selectedFileCount} unused file{selectedFileCount === 1 ? "" : "s"} selected.
          </p>
          <div className="cleanup-delete-row">
            <label className="folder-removal-option">
              <input
                type="checkbox"
                checked={removeEmptyFolders}
                onChange={(event) => setRemoveEmptyFolders(event.target.checked)}
                disabled={busy}
              />
              Remove empty folders after deletion
            </label>
            <button
              className="primary-button danger-button"
              onClick={() => void deleteSelectedSamples()}
              disabled={busy || selectedFileCount === 0}
            >
              {busy && progress?.stage === "deleting" && <span className="progress-spinner" aria-hidden="true" />}
              {busy && progress?.stage === "deleting" ? "Deleting selected samples…" : "Delete selected unused samples"}
            </button>
          </div>
        </div>
      )}

      {busy && progress?.stage === "deleting" && (
        <div className="operation-progress" role="status" aria-live="polite">
          <div className="progress-copy">
            <strong className="progress-stage"><span className="progress-spinner" aria-hidden="true" />Fresh safety checks and deletion</strong>
            <span>{progress.completed_items} / {progress.total_items}</span>
          </div>
          <progress max={Math.max(progress.total_items, 1)} value={progress.completed_items} />
          {progress.current_item && <code>{progress.current_item}</code>}
        </div>
      )}

      {deletionResult && (
        <section className="cleanup-results" aria-labelledby="cleanup-results-heading" role="status">
          <h3 id="cleanup-results-heading">Deletion results</h3>
          <p>{deletionResult.deleted_paths.length} deleted · {deletionResult.skipped_referenced_paths.length} skipped as referenced · {deletionResult.failed_items.length} failed · {deletionResult.deleted_empty_folders.length} empty folder{deletionResult.deleted_empty_folders.length === 1 ? "" : "s"} removed</p>
          {deletionResult.deleted_paths.length > 0 && (
            <ResultList title="Deleted" items={deletionResult.deleted_paths} />
          )}
          {deletionResult.skipped_referenced_paths.length > 0 && (
            <ResultList title="Skipped because a project references the file" items={deletionResult.skipped_referenced_paths} />
          )}
          {deletionResult.failed_items.length > 0 && (
            <div className="cleanup-result-group">
              <h4>Failed or unsafe</h4>
              <ul>
                {deletionResult.failed_items.map((item, index) => (
                  <li key={`${item.storage}-${item.relative_path}-${index}`}>
                    <code>{storageLabel(item.storage)}/{item.relative_path}</code>
                    <span>{item.error}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
          {deletionResult.deleted_empty_folders.length > 0 && (
            <ResultList title="Empty folders removed" items={deletionResult.deleted_empty_folders} />
          )}
          {deletionResult.empty_folder_errors.length > 0 && (
            <div className="cleanup-result-group">
              <h4>Empty folders not removed</h4>
              <ul>
                {deletionResult.empty_folder_errors.map((item, index) => (
                  <li key={`${item.storage}-${item.relative_path}-${index}`}>
                    <code>{storageLabel(item.storage)}/{item.relative_path}</code>
                    <span>{item.error}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </section>
      )}

      <div className={`status workflow-status ${error ? "status-error" : ""}`} role={error ? "alert" : "status"} aria-live="polite">
        {error || message}
      </div>
    </section>
  );
}

function ResultList({ title, items }: { title: string; items: CleanupItem[] }) {
  return (
    <div className="cleanup-result-group">
      <h4>{title}</h4>
      <ul>
        {items.map((item, index) => (
          <li key={`${item.storage}-${item.relative_path}-${index}`}>
            <code>{storageLabel(item.storage)}/{item.relative_path}</code>
          </li>
        ))}
      </ul>
    </div>
  );
}

type CleanupTreePanelProps = {
  storage: StorageLocation;
  title: string;
  tree: UnusedSampleTreeNode[];
  fileCount: number;
  selectedPaths: Set<string>;
  onToggleNode: (node: UnusedSampleTreeNode) => void;
  onToggleAll: () => void;
};

function CleanupTreePanel({
  storage,
  title,
  tree,
  fileCount,
  selectedPaths,
  onToggleNode,
  onToggleAll,
}: CleanupTreePanelProps) {
  const files = collectFilePaths(tree);
  const allSelected = files.length > 0 && files.every((path) => isPathSelected(path, selectedPaths));

  return (
    <section className="cleanup-panel" aria-labelledby={`${storage}-cleanup-heading`}>
      <div className="cleanup-panel-heading">
        <div>
          <h3 id={`${storage}-cleanup-heading`}>{title}</h3>
          <span>{fileCount} unused file{fileCount === 1 ? "" : "s"}</span>
        </div>
        <button className="secondary-button" onClick={onToggleAll} disabled={fileCount === 0}>
          {allSelected ? "Deselect all" : "Select all"}
        </button>
      </div>
      <div className="sample-tree cleanup-tree" role="tree" aria-label={`${title} unused audio files`}>
        {tree.length === 0 ? (
          <p className="empty-state">No unused supported audio files found.</p>
        ) : tree.map((node) => (
          <CleanupNodeView
            key={node.path}
            node={node}
            selectedPaths={selectedPaths}
            onToggle={onToggleNode}
          />
        ))}
      </div>
    </section>
  );
}

type CleanupNodeViewProps = {
  node: UnusedSampleTreeNode;
  selectedPaths: Set<string>;
  onToggle: (node: UnusedSampleTreeNode) => void;
};

function CleanupNodeView({ node, selectedPaths, onToggle }: CleanupNodeViewProps) {
  const [expanded, setExpanded] = useState(true);
  const hasChildren = node.is_directory && node.children.length > 0;
  const selectedByParent = hasSelectedAncestor(node.path, selectedPaths);
  const checked = isNodeSelected(node, selectedPaths);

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
        <label>
          <input
            type="checkbox"
            checked={checked}
            disabled={selectedByParent}
            onChange={() => onToggle(node)}
            aria-label={`Select ${node.is_directory ? "folder" : "file"} ${node.path}`}
          />
          <span>{node.name}</span>
          {node.is_directory && <small>{formatBytes(node.size_bytes)}</small>}
        </label>
      </div>
      {hasChildren && (
        <div className="tree-children" role="group" hidden={!expanded}>
          {node.children.map((child) => (
            <CleanupNodeView key={child.path} node={child} selectedPaths={selectedPaths} onToggle={onToggle} />
          ))}
        </div>
      )}
    </div>
  );
}

function hasSelectedAncestor(path: string, selectedPaths: Set<string>) {
  return [...selectedPaths].some((selected) => path.startsWith(`${selected}/`));
}

function isPathSelected(path: string, selectedPaths: Set<string>) {
  return selectedPaths.has(path) || hasSelectedAncestor(path, selectedPaths);
}

function isNodeSelected(node: UnusedSampleTreeNode, selectedPaths: Set<string>) {
  if (isPathSelected(node.path, selectedPaths)) return true;
  if (!node.is_directory) return false;
  const files = collectFilePaths(node.children);
  return files.length > 0 && files.every((path) => isPathSelected(path, selectedPaths));
}

function collectFilePaths(nodes: UnusedSampleTreeNode[]): string[] {
  return nodes.flatMap((node) => node.is_directory ? collectFilePaths(node.children) : [node.path]);
}

function storageLabel(storage: StorageLocation) {
  return storage === "internal" ? "Internal" : "USB";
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