import { useCallback, useEffect, useMemo, useState } from "react";
import DataEditor, { DrawHeaderCallback, GridCell, GridCellKind, GridSelection, Item, Rectangle, Theme } from "@glideapps/glide-data-grid";
import "@glideapps/glide-data-grid/dist/index.css";
import type { Column, Row } from "./api";

const theme: Partial<Theme> = {
  accentColor: "#4C8DFF",
  accentLight: "rgba(76, 141, 255, 0.18)",
  textDark: "#E6E8EB",
  textMedium: "#B4BAC4",
  textLight: "#6B7280",
  textBubble: "#E6E8EB",
  bgIconHeader: "#8A919C",
  fgIconHeader: "#16181D",
  textHeader: "#B4BAC4",
  textHeaderSelected: "#0B1220",
  bgCell: "#16181D",
  bgCellMedium: "#1B1E24",
  bgHeader: "#1B1E24",
  bgHeaderHasFocus: "#23262E",
  bgHeaderHovered: "#23262E",
  bgBubble: "#23262E",
  bgBubbleSelected: "#2F4066",
  bgSearchResult: "#4A3714",
  borderColor: "#22252C",
  horizontalBorderColor: "#22252C",
  drilldownBorder: "#3A3F4B",
  linkColor: "#4C8DFF",
  headerFontStyle: "600 12px",
  baseFontStyle: "13px",
  fontFamily: "Inter, -apple-system, BlinkMacSystemFont, sans-serif",
};

type Props = {
  columns: Column[];
  rows: Row[];
  /** Bumped whenever `rows` is mutated in place, so the grid repaints. */
  version?: number;
  /** Whether a row may be edited; omit for a read-only grid. */
  canEdit?: (row: number) => boolean;
  onEdit?: (row: number, col: number, value: string) => void;
  /** Called when the user scrolls close to the last loaded row. */
  onNearEnd?: () => void;
  onSelectCell?: (cell: Item | null) => void;
};

export function Grid({ columns, rows, version, canEdit, onEdit, onNearEnd, onSelectCell }: Props) {
  const [widths, setWidths] = useState<Record<number, number>>({});
  const [selection, setSelection] = useState<GridSelection | undefined>();
  useEffect(() => setWidths({}), [columns]);

  const gridColumns = useMemo(
    () => columns.map((c, i) => ({ title: c.name, id: `${i}`, width: widths[i] ?? 180 })),
    [columns, widths],
  );

  // Column type after the name, muted, as in the design.
  const drawHeader = useCallback(
    (a: Parameters<DrawHeaderCallback>[0], drawContent: () => void) => {
      drawContent();
      const type = columns[a.columnIndex]?.type_name;
      if (!type) return;
      const { ctx, rect } = a;
      ctx.save();
      ctx.font = `600 12px ${theme.fontFamily}`;
      const x = rect.x + 8 + ctx.measureText(a.column.title).width + 6;
      if (x < rect.x + rect.width - 8) {
        ctx.beginPath();
        ctx.rect(rect.x, rect.y, rect.width - 4, rect.height);
        ctx.clip();
        ctx.font = `11px ${theme.fontFamily}`;
        ctx.fillStyle = "#8A919C";
        ctx.textBaseline = "middle";
        ctx.fillText(type.toLowerCase(), x, rect.y + rect.height / 2);
      }
      ctx.restore();
    },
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
        readonly: !canEdit?.(row),
        style: v === null ? "faded" : "normal",
      };
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [rows, version, canEdit],
  );

  const onVisibleRegionChanged = useCallback(
    (r: Rectangle) => {
      if (r.y + r.height >= rows.length - 100) onNearEnd?.();
    },
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [rows.length, version, onNearEnd],
  );

  return (
    <DataEditor
      width="100%"
      height="100%"
      theme={theme}
      columns={gridColumns}
      rows={rows.length}
      getCellContent={getCellContent}
      rowMarkers="number"
      smoothScrollX
      smoothScrollY
      getCellsForSelection
      gridSelection={selection}
      onGridSelectionChange={(s) => {
        setSelection(s);
        onSelectCell?.(s.current?.cell ?? null);
      }}
      onColumnResize={(_, w, i) => setWidths((x) => ({ ...x, [i]: w }))}
      drawHeader={drawHeader}
      onVisibleRegionChanged={onVisibleRegionChanged}
      onCellEdited={onEdit ? ([col, row], cell) => cell.kind === GridCellKind.Text && onEdit(row, col, cell.data) : undefined}
    />
  );
}
