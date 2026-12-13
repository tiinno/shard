import { useCallback, useMemo } from "react";
import DataEditor, { GridCell, GridCellKind, Item, Rectangle } from "@glideapps/glide-data-grid";
import "@glideapps/glide-data-grid/dist/index.css";
import type { Column, Row } from "./api";

type Props = {
  columns: Column[];
  rows: Row[];
  /** Bumped whenever `rows` is mutated in place, so the grid repaints. */
  version?: number;
  editable?: boolean;
  onEdit?: (row: number, col: number, value: string) => void;
  /** Called when the user scrolls close to the last loaded row. */
  onNearEnd?: () => void;
};

export function Grid({ columns, rows, version, editable, onEdit, onNearEnd }: Props) {
  const gridColumns = useMemo(
    () => columns.map((c, i) => ({ title: c.name, id: `${i}`, width: 160 })),
    [columns],
  );

  const getCellContent = useCallback(
    ([col, row]: Item): GridCell => {
      const v = rows[row]?.[col] ?? null;
      return {
        kind: GridCellKind.Text,
        data: v ?? "",
        displayData: v ?? "NULL",
        allowOverlay: true,
        readonly: !editable,
        style: v === null ? "faded" : "normal",
      };
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [rows, version, editable],
  );

  const onVisibleRegionChanged = useCallback(
    (r: Rectangle) => {
      if (r.y + r.height >= rows.length - 100) onNearEnd?.();
    },
    [rows.length, version, onNearEnd],
  );

  return (
    <DataEditor
      width="100%"
      height="100%"
      columns={gridColumns}
      rows={rows.length}
      getCellContent={getCellContent}
      rowMarkers="number"
      smoothScrollX
      smoothScrollY
      getCellsForSelection
      onVisibleRegionChanged={onVisibleRegionChanged}
      onCellEdited={
        editable && onEdit
          ? ([col, row], cell) => cell.kind === GridCellKind.Text && onEdit(row, col, cell.data)
          : undefined
      }
    />
  );
}
