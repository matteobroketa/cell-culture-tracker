import {
  AuditChainReport,
  AuditEvent,
  BackupPayload,
  CellLine,
  Flask,
  FlaskMeasurement,
  FlaskPassageHistory,
  Incubator,
  Plate,
  PlateWell,
} from "../types";
import { toCsv } from "./csv";
import { PlateFormat, buildWellKeys } from "./plates";
import { desktopInvoke, invokeForStorage } from "./storage-runtime";
import { validateCommandArgs } from "./validation";

type InvokeFn = (command: string, args?: Record<string, unknown>) => Promise<any>;

const STORAGE_KEYS = {
  cellLines: "cellLines",
  incubators: "incubators",
  flasks: "flasks",
  plates: "plates",
  plateWells: "plateWells",
  measurements: "measurements",
  passages: "passages",
  auditEvents: "auditEvents",
} as const;

function nowIso(): string {
  return new Date().toISOString();
}

function newId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

function getStore<T>(key: string): T[] {
  try {
    const parsed = JSON.parse(localStorage.getItem(key) || "[]");
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

function setStore<T>(key: string, value: T[]): void {
  localStorage.setItem(key, JSON.stringify(value));
}

function normalizeFlaskType(value: unknown): Flask["flaskType"] {
  return value === "T25" || value === "T75" || value === "T150" ? value : "T75";
}

function normalizePlateFormat(value: unknown): Plate["format"] {
  const numeric = Number(value);
  return numeric === 6 ||
    numeric === 12 ||
    numeric === 24 ||
    numeric === 36 ||
    numeric === 48 ||
    numeric === 96
    ? (numeric as Plate["format"])
    : 96;
}

function normalizeFlask(flask: Flask): Flask {
  const normalizedName = typeof flask.flaskName === "string" ? flask.flaskName.trim() : "";
  const normalizedMedium = typeof flask.medium === "string" ? flask.medium.trim() : "";
  return {
    ...flask,
    flaskName: normalizedName || undefined,
    medium: normalizedMedium || undefined,
    flaskType: normalizeFlaskType((flask as Partial<Flask>).flaskType),
  };
}

function getMockFlasks(): Flask[] {
  return getStore<Flask>(STORAGE_KEYS.flasks).map(normalizeFlask);
}

function setMockFlasks(flasks: Flask[]): void {
  setStore(STORAGE_KEYS.flasks, flasks.map(normalizeFlask));
}

function normalizePlate(plate: Plate): Plate {
  return {
    ...plate,
    name: (plate.name || "").trim(),
    format: normalizePlateFormat((plate as Partial<Plate>).format),
    primaryCellLineId: plate.primaryCellLineId || undefined,
  };
}

function getMockPlates(): Plate[] {
  return getStore<Plate>(STORAGE_KEYS.plates).map(normalizePlate);
}

function setMockPlates(plates: Plate[]): void {
  setStore(STORAGE_KEYS.plates, plates.map(normalizePlate));
}

function getMockPlateWells(): PlateWell[] {
  return getStore<PlateWell>(STORAGE_KEYS.plateWells);
}

function setMockPlateWells(wells: PlateWell[]): void {
  setStore(STORAGE_KEYS.plateWells, wells);
}

function getMockAuditEvents(): AuditEvent[] {
  return getStore<AuditEvent>(STORAGE_KEYS.auditEvents).sort(
    (a, b) => new Date(a.timestamp).getTime() - new Date(b.timestamp).getTime(),
  );
}

function setMockAuditEvents(events: AuditEvent[]): void {
  setStore(STORAGE_KEYS.auditEvents, events);
}

function addMockAuditEvent(
  action: string,
  entityType: string,
  entityId: string,
  details?: string,
  operatorInitials?: string,
): void {
  const events = getMockAuditEvents();
  events.push({
    id: newId(),
    timestamp: nowIso(),
    action,
    entityType,
    entityId,
    operatorInitials: operatorInitials?.trim() || undefined,
    details: details?.trim() || undefined,
  });
  setMockAuditEvents(events);
}

function getLatestMockDensity(
  flask: Flask,
  passages: FlaskPassageHistory[],
  measurements: FlaskMeasurement[],
): number {
  const latestMeasurement = measurements
    .filter((m) => m.flaskId === flask.id)
    .sort((a, b) => new Date(b.timestamp).getTime() - new Date(a.timestamp).getTime())[0];
  if (latestMeasurement) {
    return latestMeasurement.measuredCellDensity;
  }

  const latestPassage = passages
    .filter((p) => p.flaskId === flask.id)
    .sort((a, b) => new Date(b.timestamp).getTime() - new Date(a.timestamp).getTime())[0];
  if (latestPassage) {
    return latestPassage.cellDensityAtPassage;
  }

  return flask.initialCellDensity;
}


// Mock implementation for browser-only workflow.
// Exported for tests; the app uses it only through `invoke` below.
export const createMockInvoke = (): InvokeFn => {
  const touchMockFlask = (flaskId: string) => {
    const flasks = getMockFlasks();
    const flaskIndex = flasks.findIndex((flask) => flask.id === flaskId);
    if (flaskIndex >= 0) {
      flasks[flaskIndex] = {
        ...flasks[flaskIndex],
        updatedAt: nowIso(),
      };
      setMockFlasks(flasks);
    }
  };

  const executeMockPassage = (
    flaskId: string,
    dilutionFactor: number,
    volume: number,
  ): FlaskPassageHistory => {
    const flasks = getMockFlasks();
    const passages = getStore<FlaskPassageHistory>(STORAGE_KEYS.passages);
    const measurements = getStore<FlaskMeasurement>(STORAGE_KEYS.measurements);
    const flaskIndex = flasks.findIndex((flask) => flask.id === flaskId);
    if (flaskIndex < 0) {
      throw new Error("Flask not found");
    }

    const flask = flasks[flaskIndex];
    const sourceDensity = getLatestMockDensity(flask, passages, measurements);
    const cellDensityAtPassage = sourceDensity / dilutionFactor;

    const newPassage: FlaskPassageHistory = {
      id: newId(),
      flaskId,
      passageNumber: flask.passageNumber + 1,
      dilutionFactor,
      cellDensityAtPassage,
      volume,
      timestamp: nowIso(),
    };
    passages.push(newPassage);
    setStore(STORAGE_KEYS.passages, passages);

    flasks[flaskIndex] = {
      ...flask,
      passageNumber: newPassage.passageNumber,
      volume,
      initialCellDensity: cellDensityAtPassage,
      initialCellCount: cellDensityAtPassage * volume,
      updatedAt: nowIso(),
    };
    setMockFlasks(flasks);

    return newPassage;
  };

  return async (command: string, args: Record<string, unknown> = {}) => {
    // Same input rules the desktop backend enforces (see validation.ts).
    validateCommandArgs(command, args);
    switch (command) {
      case "create_cell_line": {
        const cellLines = getStore<CellLine>(STORAGE_KEYS.cellLines);
        const normalizedName = String(args.name || "").trim();
        const duplicateExists = cellLines.some(
          (line) => line.name.trim().toLowerCase() === normalizedName.toLowerCase(),
        );
        if (duplicateExists) {
          throw new Error("Cell line already exists, please name differently or edit");
        }
        const newCellLine: CellLine = {
          id: newId(),
          name: normalizedName,
          doublingTime: Number(args.doublingTime),
          maxDensity: Number(args.maxDensity),
          yellowAlertThreshold: Number(args.yellowAlertThreshold),
          redAlertThreshold: Number(args.redAlertThreshold),
          createdAt: nowIso(),
        };
        cellLines.push(newCellLine);
        setStore(STORAGE_KEYS.cellLines, cellLines);
        addMockAuditEvent(
          "create",
          "cell_line",
          newCellLine.id,
          `name=${newCellLine.name}`,
        );
        return newCellLine;
      }

      case "get_cell_lines":
        return getStore<CellLine>(STORAGE_KEYS.cellLines);

      case "update_cell_line": {
        const cellLines = getStore<CellLine>(STORAGE_KEYS.cellLines);
        const index = cellLines.findIndex((line) => line.id === args.id);
        if (index < 0) {
          throw new Error("Cell line not found");
        }
        const normalizedName = String(args.name || cellLines[index].name).trim();
        const duplicateExists = cellLines.some(
          (line) =>
            line.id !== cellLines[index].id &&
            line.name.trim().toLowerCase() === normalizedName.toLowerCase(),
        );
        if (duplicateExists) {
          throw new Error("Cell line already exists, please name differently or edit");
        }
        cellLines[index] = {
          ...cellLines[index],
          name: normalizedName,
          doublingTime: Number(args.doublingTime),
          maxDensity: Number(args.maxDensity),
          yellowAlertThreshold: Number(args.yellowAlertThreshold),
          redAlertThreshold: Number(args.redAlertThreshold),
        };
        setStore(STORAGE_KEYS.cellLines, cellLines);
        addMockAuditEvent(
          "update",
          "cell_line",
          cellLines[index].id,
          `name=${cellLines[index].name}`,
        );
        return cellLines[index];
      }

      case "delete_cell_line": {
        const id = String(args.id);
        const cellLines = getStore<CellLine>(STORAGE_KEYS.cellLines).filter((line) => line.id !== id);
        setStore(STORAGE_KEYS.cellLines, cellLines);

        const flasks = getMockFlasks();
        const removedFlaskIds = new Set(
          flasks.filter((flask) => flask.cellLineId === id).map((flask) => flask.id),
        );
        setMockFlasks(flasks.filter((flask) => flask.cellLineId !== id));
        setStore(
          STORAGE_KEYS.measurements,
          getStore<FlaskMeasurement>(STORAGE_KEYS.measurements).filter(
            (measurement) => !removedFlaskIds.has(measurement.flaskId),
          ),
        );
        setStore(
          STORAGE_KEYS.passages,
          getStore<FlaskPassageHistory>(STORAGE_KEYS.passages).filter(
            (passage) => !removedFlaskIds.has(passage.flaskId),
          ),
        );
        addMockAuditEvent("delete", "cell_line", id);
        return undefined;
      }

      case "create_incubator": {
        const incubators = getStore<Incubator>(STORAGE_KEYS.incubators);
        const newIncubator: Incubator = {
          id: newId(),
          name: String(args.name || "").trim(),
          temperature: Number(args.temperature),
          description: args.description ? String(args.description) : undefined,
          createdAt: nowIso(),
        };
        incubators.push(newIncubator);
        setStore(STORAGE_KEYS.incubators, incubators);
        addMockAuditEvent(
          "create",
          "incubator",
          newIncubator.id,
          `name=${newIncubator.name};temperature=${newIncubator.temperature}`,
        );
        return newIncubator;
      }

      case "get_incubators":
        return getStore<Incubator>(STORAGE_KEYS.incubators);

      case "update_incubator": {
        const incubators = getStore<Incubator>(STORAGE_KEYS.incubators);
        const index = incubators.findIndex((incubator) => incubator.id === args.id);
        if (index < 0) {
          throw new Error("Incubator not found");
        }
        incubators[index] = {
          ...incubators[index],
          name: String(args.name || incubators[index].name),
          temperature: Number(args.temperature),
          description: args.description ? String(args.description) : undefined,
        };
        setStore(STORAGE_KEYS.incubators, incubators);
        addMockAuditEvent(
          "update",
          "incubator",
          incubators[index].id,
          `name=${incubators[index].name};temperature=${incubators[index].temperature}`,
        );
        return incubators[index];
      }

      case "delete_incubator": {
        const id = String(args.id);
        setStore(
          STORAGE_KEYS.incubators,
          getStore<Incubator>(STORAGE_KEYS.incubators).filter((incubator) => incubator.id !== id),
        );

        const flasks = getMockFlasks();
        const removedFlaskIds = new Set(
          flasks.filter((flask) => flask.incubatorId === id).map((flask) => flask.id),
        );
        setMockFlasks(flasks.filter((flask) => flask.incubatorId !== id));
        setStore(
          STORAGE_KEYS.measurements,
          getStore<FlaskMeasurement>(STORAGE_KEYS.measurements).filter(
            (measurement) => !removedFlaskIds.has(measurement.flaskId),
          ),
        );
        setStore(
          STORAGE_KEYS.passages,
          getStore<FlaskPassageHistory>(STORAGE_KEYS.passages).filter(
            (passage) => !removedFlaskIds.has(passage.flaskId),
          ),
        );
        addMockAuditEvent("delete", "incubator", id);
        return undefined;
      }

      case "create_flask": {
        const flasks = getMockFlasks();
        const createdAt = nowIso();
        const newFlask: Flask = {
          id: newId(),
          incubatorId: String(args.incubatorId),
          cellLineId: String(args.cellLineId),
          flaskName: args.flaskName ? String(args.flaskName).trim() : undefined,
          flaskType: String(args.flaskType || "T75") as Flask["flaskType"],
          medium: args.medium ? String(args.medium).trim() : undefined,
          volume: Number(args.volume),
          passageNumber: Number(args.passageNumber),
          initialCellDensity: Number(args.initialCellDensity),
          initialCellCount: Number(args.initialCellCount),
          createdAt,
          updatedAt: createdAt,
        };
        flasks.push(newFlask);
        setMockFlasks(flasks);
        addMockAuditEvent(
          "create",
          "flask",
          newFlask.id,
          `incubatorId=${newFlask.incubatorId};cellLineId=${newFlask.cellLineId};flaskType=${newFlask.flaskType};medium=${newFlask.medium || ""}`,
        );
        return newFlask;
      }

      case "update_flask_name": {
        const id = String(args.id);
        const flasks = getMockFlasks();
        const index = flasks.findIndex((flask) => flask.id === id);
        if (index < 0) {
          throw new Error("Flask not found");
        }
        const normalizedName = args.flaskName ? String(args.flaskName).trim() : "";
        flasks[index] = {
          ...flasks[index],
          flaskName: normalizedName || undefined,
          updatedAt: nowIso(),
        };
        setMockFlasks(flasks);
        addMockAuditEvent(
          "update",
          "flask",
          id,
          `flaskName=${flasks[index].flaskName || ""}`,
        );
        return flasks[index];
      }

      case "update_flask_medium": {
        const id = String(args.id);
        const flasks = getMockFlasks();
        const index = flasks.findIndex((flask) => flask.id === id);
        if (index < 0) {
          throw new Error("Flask not found");
        }
        const normalizedMedium = args.medium ? String(args.medium).trim() : "";
        flasks[index] = {
          ...flasks[index],
          medium: normalizedMedium || undefined,
          updatedAt: nowIso(),
        };
        setMockFlasks(flasks);
        addMockAuditEvent(
          "update",
          "flask",
          id,
          `medium=${flasks[index].medium || ""}`,
        );
        return flasks[index];
      }

      case "get_flasks": {
        const incubatorId = String(args.incubatorId);
        return getMockFlasks().filter(
          (flask) => flask.incubatorId === incubatorId,
        );
      }

      case "delete_flask": {
        const id = String(args.id);
        setMockFlasks(getMockFlasks().filter((flask) => flask.id !== id));
        setStore(
          STORAGE_KEYS.measurements,
          getStore<FlaskMeasurement>(STORAGE_KEYS.measurements).filter(
            (measurement) => measurement.flaskId !== id,
          ),
        );
        setStore(
          STORAGE_KEYS.passages,
          getStore<FlaskPassageHistory>(STORAGE_KEYS.passages).filter(
            (passage) => passage.flaskId !== id,
          ),
        );
        addMockAuditEvent("delete", "flask", id);
        return undefined;
      }

      case "create_plate": {
        const plates = getMockPlates();
        const plateWells = getMockPlateWells();
        const createdAt = nowIso();
        const format = normalizePlateFormat(args.format);
        const isMixed = Boolean(args.isMixed);
        const plate: Plate = {
          id: newId(),
          incubatorId: String(args.incubatorId),
          name: String(args.name || "").trim(),
          format,
          isMixed,
          primaryCellLineId: isMixed
            ? undefined
            : (args.primaryCellLineId ? String(args.primaryCellLineId) : undefined),
          createdAt,
          updatedAt: createdAt,
        };
        plates.push(plate);
        setMockPlates(plates);

        const wellKeys = buildWellKeys(format as PlateFormat);
        for (const wellKey of wellKeys) {
          plateWells.push({
            id: newId(),
            plateId: plate.id,
            wellKey,
            updatedAt: createdAt,
          });
        }
        setMockPlateWells(plateWells);
        addMockAuditEvent(
          "create",
          "plate",
          plate.id,
          `incubatorId=${plate.incubatorId};name=${plate.name};format=${plate.format};mixed=${plate.isMixed}`,
        );
        return plate;
      }

      case "get_plates": {
        const incubatorId = String(args.incubatorId);
        return getMockPlates().filter((plate) => plate.incubatorId === incubatorId);
      }

      case "delete_plate": {
        const id = String(args.id);
        setMockPlates(getMockPlates().filter((plate) => plate.id !== id));
        setMockPlateWells(getMockPlateWells().filter((well) => well.plateId !== id));
        addMockAuditEvent("delete", "plate", id);
        return undefined;
      }

      case "get_plate_wells": {
        const plateId = String(args.plateId);
        return getMockPlateWells()
          .filter((well) => well.plateId === plateId)
          .sort((a, b) => a.wellKey.localeCompare(b.wellKey, undefined, { numeric: true }));
      }

      case "set_plate_wells": {
        const plateId = String(args.plateId);
        const selectedKeys = ((args.wellKeys as string[]) || [])
          .map((key) => String(key).trim().toUpperCase())
          .filter(Boolean);
        if (selectedKeys.length === 0) {
          throw new Error("At least one well key is required");
        }

        const now = nowIso();
        const normalizedCellLineId = args.cellLineId ? String(args.cellLineId) : undefined;
        const normalizedDensity =
          args.seedingDensity === null || args.seedingDensity === undefined
            ? undefined
            : Number(args.seedingDensity);
        const normalizedNotes = args.notes ? String(args.notes) : undefined;

        const wells = getMockPlateWells();
        for (const key of selectedKeys) {
          const index = wells.findIndex((well) => well.plateId === plateId && well.wellKey === key);
          if (index >= 0) {
            wells[index] = {
              ...wells[index],
              cellLineId: normalizedCellLineId,
              seedingDensity: Number.isFinite(normalizedDensity) ? normalizedDensity : undefined,
              notes: normalizedNotes || undefined,
              updatedAt: now,
            };
          } else {
            wells.push({
              id: newId(),
              plateId,
              wellKey: key,
              cellLineId: normalizedCellLineId,
              seedingDensity: Number.isFinite(normalizedDensity) ? normalizedDensity : undefined,
              notes: normalizedNotes || undefined,
              updatedAt: now,
            });
          }
        }
        setMockPlateWells(wells);

        const plates = getMockPlates();
        const plateIndex = plates.findIndex((plate) => plate.id === plateId);
        if (plateIndex >= 0) {
          plates[plateIndex] = {
            ...plates[plateIndex],
            updatedAt: now,
          };
          setMockPlates(plates);
        }

        addMockAuditEvent(
          "update",
          "plate_layout",
          plateId,
          `wellCount=${selectedKeys.length};cellLineId=${normalizedCellLineId || ""};seedingDensity=${
            Number.isFinite(normalizedDensity) ? normalizedDensity : ""
          };notesPresent=${Boolean(normalizedNotes)}`,
        );

        return wells
          .filter((well) => well.plateId === plateId)
          .sort((a, b) => a.wellKey.localeCompare(b.wellKey, undefined, { numeric: true }));
      }

      case "add_measurement": {
        const measurements = getStore<FlaskMeasurement>(STORAGE_KEYS.measurements);
        const normalizedOperator =
          typeof args.operatorInitials === "string" && args.operatorInitials.trim()
            ? args.operatorInitials.trim().toUpperCase()
            : undefined;
        const newMeasurement: FlaskMeasurement = {
          id: newId(),
          flaskId: String(args.flaskId),
          timestamp: nowIso(),
          measuredCellDensity: Number(args.measuredCellDensity),
          volume: Number(args.volume),
          operatorInitials: normalizedOperator,
          notes: args.notes ? String(args.notes) : undefined,
        };
        measurements.push(newMeasurement);
        setStore(STORAGE_KEYS.measurements, measurements);
        touchMockFlask(newMeasurement.flaskId);
        addMockAuditEvent(
          "create",
          "measurement",
          newMeasurement.id,
          `flaskId=${newMeasurement.flaskId};density=${newMeasurement.measuredCellDensity};volume=${newMeasurement.volume}`,
          normalizedOperator,
        );
        return newMeasurement;
      }

      case "get_measurements": {
        const flaskId = String(args.flaskId);
        return getStore<FlaskMeasurement>(STORAGE_KEYS.measurements)
          .filter((measurement) => measurement.flaskId === flaskId)
          .sort((a, b) => new Date(a.timestamp).getTime() - new Date(b.timestamp).getTime());
      }

      case "edit_measurement": {
        const measurements = getStore<FlaskMeasurement>(STORAGE_KEYS.measurements);
        const index = measurements.findIndex((measurement) => measurement.id === args.id);
        if (index < 0) {
          throw new Error("Measurement not found");
        }
        const normalizedOperator =
          typeof args.operatorInitials === "string" && args.operatorInitials.trim()
            ? args.operatorInitials.trim().toUpperCase()
            : undefined;
        measurements[index] = {
          ...measurements[index],
          measuredCellDensity: Number(args.measuredCellDensity),
          volume: Number(args.volume),
          operatorInitials: normalizedOperator,
          notes: args.notes ? String(args.notes) : undefined,
        };
        setStore(STORAGE_KEYS.measurements, measurements);
        touchMockFlask(measurements[index].flaskId);
        addMockAuditEvent(
          "update",
          "measurement",
          measurements[index].id,
          `flaskId=${measurements[index].flaskId};density=${measurements[index].measuredCellDensity};volume=${measurements[index].volume}`,
          normalizedOperator,
        );
        return measurements[index];
      }

      case "delete_measurement": {
        const id = String(args.id);
        const existing = getStore<FlaskMeasurement>(STORAGE_KEYS.measurements).find(
          (measurement) => measurement.id === id,
        );
        setStore(
          STORAGE_KEYS.measurements,
          getStore<FlaskMeasurement>(STORAGE_KEYS.measurements).filter(
            (measurement) => measurement.id !== id,
          ),
        );
        if (existing) {
          touchMockFlask(existing.flaskId);
          addMockAuditEvent(
            "delete",
            "measurement",
            id,
            `flaskId=${existing.flaskId};density=${existing.measuredCellDensity};volume=${existing.volume}`,
            existing.operatorInitials,
          );
        }
        return undefined;
      }

      case "passage_flask": {
        const flaskId = String(args.flaskId);
        const dilutionFactor = Number(args.dilutionFactor);
        const volume = Number(args.volume);
        const passage = executeMockPassage(flaskId, dilutionFactor, volume);
        const normalizedOperator =
          typeof args.operatorInitials === "string" && args.operatorInitials.trim()
            ? args.operatorInitials.trim().toUpperCase()
            : undefined;
        const passages = getStore<FlaskPassageHistory>(STORAGE_KEYS.passages);
        const index = passages.findIndex((entry) => entry.id === passage.id);
        if (index >= 0) {
          passages[index] = { ...passages[index], operatorInitials: normalizedOperator };
          setStore(STORAGE_KEYS.passages, passages);
          addMockAuditEvent(
            "create",
            "passage",
            passage.id,
            `flaskId=${passage.flaskId};passage=${passage.passageNumber};dilutionFactor=${passage.dilutionFactor};volume=${passage.volume}`,
            normalizedOperator,
          );
          return passages[index];
        }
        return passage;
      }

      case "get_passage_history": {
        const flaskId = String(args.flaskId);
        return getStore<FlaskPassageHistory>(STORAGE_KEYS.passages)
          .filter((passage) => passage.flaskId === flaskId)
          .sort((a, b) => new Date(a.timestamp).getTime() - new Date(b.timestamp).getTime());
      }

      case "edit_passage": {
        const passages = getStore<FlaskPassageHistory>(STORAGE_KEYS.passages);
        const passageIndex = passages.findIndex((passage) => passage.id === args.id);
        if (passageIndex < 0) {
          throw new Error("Passage not found");
        }

        const existing = passages[passageIndex];
        const dilutionFactor = Number(args.dilutionFactor);
        const volume = Number(args.volume);
        const normalizedOperator =
          typeof args.operatorInitials === "string" && args.operatorInitials.trim()
            ? args.operatorInitials.trim().toUpperCase()
            : undefined;
        const sourceDensity = existing.cellDensityAtPassage * existing.dilutionFactor;
        const recalculatedDensity = sourceDensity / dilutionFactor;

        passages[passageIndex] = {
          ...existing,
          dilutionFactor,
          volume,
          cellDensityAtPassage: recalculatedDensity,
          operatorInitials: normalizedOperator,
        };
        setStore(STORAGE_KEYS.passages, passages);
        touchMockFlask(existing.flaskId);
        addMockAuditEvent(
          "update",
          "passage",
          existing.id,
          `flaskId=${existing.flaskId};passage=${existing.passageNumber};dilutionFactor=${dilutionFactor};volume=${volume}`,
          normalizedOperator,
        );

        // Update flask snapshot if this is the latest passage for the flask.
        const latestPassage = passages
          .filter((passage) => passage.flaskId === existing.flaskId)
          .sort((a, b) => new Date(b.timestamp).getTime() - new Date(a.timestamp).getTime())[0];
        if (latestPassage && latestPassage.id === existing.id) {
          const flasks = getMockFlasks();
          const flaskIndex = flasks.findIndex((flask) => flask.id === existing.flaskId);
          if (flaskIndex >= 0) {
            flasks[flaskIndex] = {
              ...flasks[flaskIndex],
              passageNumber: existing.passageNumber,
              volume,
              initialCellDensity: recalculatedDensity,
              initialCellCount: recalculatedDensity * volume,
              updatedAt: nowIso(),
            };
            setMockFlasks(flasks);
          }
        }

        return passages[passageIndex];
      }

      case "batch_passage_flasks": {
        const flaskIds = (args.flaskIds as string[]) || [];
        const dilutionFactor = Number(args.dilutionFactor);
        const volume = Number(args.volume);
        const normalizedOperator =
          typeof args.operatorInitials === "string" && args.operatorInitials.trim()
            ? args.operatorInitials.trim().toUpperCase()
            : undefined;
        const results: FlaskPassageHistory[] = [];

        for (const flaskId of flaskIds) {
          const created = executeMockPassage(flaskId, dilutionFactor, volume);
          results.push({ ...created, operatorInitials: normalizedOperator });
          addMockAuditEvent(
            "create",
            "passage",
            created.id,
            `flaskId=${created.flaskId};passage=${created.passageNumber};dilutionFactor=${created.dilutionFactor};volume=${created.volume}`,
            normalizedOperator,
          );
        }
        const passages = getStore<FlaskPassageHistory>(STORAGE_KEYS.passages).map((passage) =>
          results.some((created) => created.id === passage.id)
            ? {
                ...passage,
                operatorInitials: normalizedOperator,
              }
            : passage,
        );
        setStore(STORAGE_KEYS.passages, passages);
        return results;
      }

      case "get_audit_events":
        return getMockAuditEvents();

      case "verify_audit_chain": {
        // Browser mock storage keeps no hash chain; report that honestly.
        const report: AuditChainReport = {
          valid: false,
          eventCount: getMockAuditEvents().length,
          headHash: "",
          firstInvalidSeq: null,
          problem: "Browser mock mode does not keep a verifiable audit chain.",
        };
        return report;
      }

      case "export_backup": {
        const payload: BackupPayload = {
          version: "1",
          exportedAt: nowIso(),
          incubators: getStore<Incubator>(STORAGE_KEYS.incubators),
          cellLines: getStore<CellLine>(STORAGE_KEYS.cellLines),
          flasks: getMockFlasks(),
          plates: getMockPlates(),
          measurements: getStore<FlaskMeasurement>(STORAGE_KEYS.measurements),
          passages: getStore<FlaskPassageHistory>(STORAGE_KEYS.passages),
          plateWells: getMockPlateWells(),
          auditEvents: getMockAuditEvents(),
        };
        return payload;
      }

      case "import_backup": {
        const payload = args.payload as BackupPayload;
        if (args.replaceExisting === false) {
          throw new Error("Merge restore is not supported. Use replaceExisting=true.");
        }
        if (!payload || typeof payload !== "object" || Array.isArray(payload) ||
            payload.version !== "1" || typeof payload.exportedAt !== "string") {
          throw new Error("Invalid backup payload");
        }
        // Validate every collection before replacing any persisted data.
        for (const key of Object.keys(STORAGE_KEYS) as (keyof typeof STORAGE_KEYS)[]) {
          const records = payload[key];
          if (!Array.isArray(records) || records.some(record =>
            !record || typeof record !== "object" || Array.isArray(record) ||
            typeof record.id !== "string")) {
            throw new Error(`Invalid backup collection: ${key}`);
          }
        }
        if (payload.auditEvents.some(event => typeof event.timestamp !== "string")) {
          throw new Error("Invalid backup collection: auditEvents timestamp");
        }
        // Normalization can reject malformed records too; prepare it before writes.
        const flasks = payload.flasks.map(normalizeFlask);
        const plates = payload.plates.map(normalizePlate);
        setStore(STORAGE_KEYS.incubators, payload.incubators);
        setStore(STORAGE_KEYS.cellLines, payload.cellLines);
        setStore(STORAGE_KEYS.flasks, flasks);
        setStore(STORAGE_KEYS.plates, plates);
        setStore(STORAGE_KEYS.measurements, payload.measurements);
        setStore(STORAGE_KEYS.passages, payload.passages);
        setMockPlateWells(payload.plateWells);
        setStore(STORAGE_KEYS.auditEvents, payload.auditEvents);
        addMockAuditEvent(
          "import",
          "backup",
          "system",
          `version=${payload.version};exportedAt=${payload.exportedAt}`,
        );
        return undefined;
      }

      case "export_to_csv": {
        const incubators = getStore<Incubator>(STORAGE_KEYS.incubators);
        const cellLines = getStore<CellLine>(STORAGE_KEYS.cellLines);
        const flasks = getMockFlasks();
        const plates = getMockPlates();
        const plateWells = getMockPlateWells();
        const measurements = getStore<FlaskMeasurement>(STORAGE_KEYS.measurements);
        const passages = getStore<FlaskPassageHistory>(STORAGE_KEYS.passages);

        const headers = [
          "recordType",
          "id",
          "flaskType",
          "plateFormat",
          "wellKey",
          "incubatorId",
          "cellLineId",
          "flaskId",
          "name",
          "timestamp",
          "passageNumber",
          "measuredCellDensity",
          "dilutionFactor",
          "cellDensityAtPassage",
          "volume",
          "temperature",
          "operatorInitials",
          "notes",
          "createdAt",
          "updatedAt",
        ];

        const rows: unknown[][] = [];
        for (const incubator of incubators) {
          rows.push([
            "incubator",
            incubator.id,
            "",
            "",
            "",
            incubator.id,
            "",
            "",
            incubator.name,
            "",
            "",
            "",
            "",
            "",
            "",
            incubator.temperature,
            "",
            incubator.description || "",
            incubator.createdAt,
            "",
          ]);
        }
        for (const line of cellLines) {
          rows.push([
            "cellLine",
            line.id,
            "",
            "",
            "",
            "",
            line.id,
            "",
            line.name,
            "",
            "",
            "",
            "",
            "",
            line.maxDensity,
            line.doublingTime,
            "",
            `yellow=${line.yellowAlertThreshold};red=${line.redAlertThreshold}`,
            line.createdAt,
            "",
          ]);
        }
        for (const flask of flasks) {
          rows.push([
            "flask",
            flask.id,
            flask.flaskType,
            "",
            "",
            flask.incubatorId,
            flask.cellLineId,
            flask.id,
            flask.flaskName || "",
            "",
            flask.passageNumber,
            flask.initialCellDensity,
            "",
            "",
            flask.volume,
            "",
            "",
            `initialCellCount=${flask.initialCellCount};medium=${flask.medium || ""}`,
            flask.createdAt,
            flask.updatedAt,
          ]);
        }
        for (const plate of plates) {
          rows.push([
            "plate",
            plate.id,
            "",
            plate.format,
            "",
            plate.incubatorId,
            plate.primaryCellLineId || "",
            "",
            plate.name,
            "",
            "",
            "",
            "",
            "",
            "",
            `mixed=${plate.isMixed}`,
            plate.createdAt,
            plate.updatedAt,
          ]);
        }
        for (const well of plateWells) {
          const plate = plates.find((entry) => entry.id === well.plateId);
          rows.push([
            "plateWell",
            well.id,
            "",
            plate?.format || "",
            well.wellKey,
            plate?.incubatorId || "",
            well.cellLineId || "",
            "",
            "",
            well.updatedAt,
            "",
            "",
            well.seedingDensity ?? "",
            "",
            "",
            well.notes || "",
            "",
            "",
          ]);
        }
        for (const measurement of measurements) {
          rows.push([
            "measurement",
            measurement.id,
            flasks.find((f) => f.id === measurement.flaskId)?.flaskType || "",
            "",
            "",
            "",
            "",
            measurement.flaskId,
            "",
            measurement.timestamp,
            "",
            measurement.measuredCellDensity,
            "",
            "",
            measurement.volume,
            "",
            measurement.operatorInitials || "",
            measurement.notes || "",
            "",
            "",
          ]);
        }
        for (const passage of passages) {
          rows.push([
            "passage",
            passage.id,
            flasks.find((f) => f.id === passage.flaskId)?.flaskType || "",
            "",
            "",
            "",
            "",
            passage.flaskId,
            "",
            passage.timestamp,
            passage.passageNumber,
            "",
            passage.dilutionFactor,
            passage.cellDensityAtPassage,
            passage.volume,
            "",
            passage.operatorInitials || "",
            "",
            "",
            "",
          ]);
        }

        return toCsv(headers, rows);
      }

      default:
        throw new Error(`Unknown command: ${command}`);
    }
  };
};

// Desktop record access is blocked until storage selection/migration completes.
const invoke: InvokeFn = invokeForStorage(createMockInvoke());

// Incubator API
export async function createIncubator(
  name: string,
  temperature: number,
  description?: string,
): Promise<Incubator> {
  return invoke("create_incubator", { name, temperature, description });
}

export async function getIncubators(): Promise<Incubator[]> {
  return invoke("get_incubators");
}

export async function updateIncubator(
  id: string,
  name: string,
  temperature: number,
  description?: string,
): Promise<Incubator> {
  return invoke("update_incubator", { id, name, temperature, description });
}

export async function deleteIncubator(id: string): Promise<void> {
  return invoke("delete_incubator", { id });
}

// Flask API
export async function createFlask(
  incubatorId: string,
  cellLineId: string,
  flaskType: Flask["flaskType"],
  medium: string | undefined,
  volume: number,
  passageNumber: number,
  initialCellDensity: number,
  initialCellCount: number,
  flaskName?: string,
): Promise<Flask> {
  return invoke("create_flask", {
    incubatorId,
    cellLineId,
    flaskName,
    flaskType,
    medium,
    volume,
    passageNumber,
    initialCellDensity,
    initialCellCount,
  });
}

export async function getFlasks(incubatorId: string): Promise<Flask[]> {
  return invoke("get_flasks", { incubatorId });
}

export async function deleteFlask(id: string): Promise<void> {
  return invoke("delete_flask", { id });
}

export async function updateFlaskName(
  id: string,
  flaskName?: string,
): Promise<Flask> {
  return invoke("update_flask_name", { id, flaskName });
}

export async function updateFlaskMedium(
  id: string,
  medium?: string,
): Promise<Flask> {
  return invoke("update_flask_medium", { id, medium });
}

// Plate API
export async function createPlate(
  incubatorId: string,
  name: string,
  format: Plate["format"],
  isMixed: boolean,
  primaryCellLineId?: string,
): Promise<Plate> {
  return invoke("create_plate", {
    incubatorId,
    name,
    format,
    isMixed,
    primaryCellLineId,
  });
}

export async function getPlates(incubatorId: string): Promise<Plate[]> {
  return invoke("get_plates", { incubatorId });
}

export async function deletePlate(id: string): Promise<void> {
  return invoke("delete_plate", { id });
}

export async function getPlateWells(plateId: string): Promise<PlateWell[]> {
  return invoke("get_plate_wells", { plateId });
}

export async function setPlateWells(
  plateId: string,
  wellKeys: string[],
  cellLineId?: string,
  seedingDensity?: number,
  notes?: string,
): Promise<PlateWell[]> {
  return invoke("set_plate_wells", {
    plateId,
    wellKeys,
    cellLineId,
    seedingDensity,
    notes,
  });
}

// Cell line API
export async function createCellLine(
  name: string,
  doublingTime: number,
  maxDensity: number,
  yellowAlertThreshold: number,
  redAlertThreshold: number,
): Promise<CellLine> {
  return invoke("create_cell_line", {
    name,
    doublingTime,
    maxDensity,
    yellowAlertThreshold,
    redAlertThreshold,
  });
}

export async function getCellLines(): Promise<CellLine[]> {
  return invoke("get_cell_lines");
}

export async function updateCellLine(
  id: string,
  name: string,
  doublingTime: number,
  maxDensity: number,
  yellowAlertThreshold: number,
  redAlertThreshold: number,
): Promise<CellLine> {
  return invoke("update_cell_line", {
    id,
    name,
    doublingTime,
    maxDensity,
    yellowAlertThreshold,
    redAlertThreshold,
  });
}

export async function deleteCellLine(id: string): Promise<void> {
  return invoke("delete_cell_line", { id });
}

// Measurement API
export async function addMeasurement(
  flaskId: string,
  measuredCellDensity: number,
  volume: number,
  operatorInitials?: string,
  notes?: string,
): Promise<FlaskMeasurement> {
  return invoke("add_measurement", {
    flaskId,
    measuredCellDensity,
    volume,
    operatorInitials,
    notes,
  });
}

export async function getMeasurements(flaskId: string): Promise<FlaskMeasurement[]> {
  return invoke("get_measurements", { flaskId });
}

export async function editMeasurement(
  id: string,
  measuredCellDensity: number,
  volume: number,
  operatorInitials?: string,
  notes?: string,
): Promise<FlaskMeasurement> {
  return invoke("edit_measurement", {
    id,
    measuredCellDensity,
    volume,
    operatorInitials,
    notes,
  });
}

export async function deleteMeasurement(id: string): Promise<void> {
  return invoke("delete_measurement", { id });
}

// Passage API
export async function passageFlask(
  flaskId: string,
  dilutionFactor: number,
  volume: number,
  operatorInitials?: string,
): Promise<FlaskPassageHistory> {
  return invoke("passage_flask", { flaskId, dilutionFactor, volume, operatorInitials });
}

export async function getPassageHistory(flaskId: string): Promise<FlaskPassageHistory[]> {
  return invoke("get_passage_history", { flaskId });
}

export async function editPassage(
  id: string,
  dilutionFactor: number,
  volume: number,
  operatorInitials?: string,
): Promise<FlaskPassageHistory> {
  return invoke("edit_passage", { id, dilutionFactor, volume, operatorInitials });
}

// Batch operations
export async function batchPassageFlasks(
  flaskIds: string[],
  dilutionFactor: number,
  volume: number,
  operatorInitials?: string,
): Promise<FlaskPassageHistory[]> {
  return invoke("batch_passage_flasks", {
    flaskIds,
    dilutionFactor,
    volume,
    operatorInitials,
  });
}

export async function exportToCSV(): Promise<string> {
  return invoke("export_to_csv");
}

export async function getAuditEvents(): Promise<AuditEvent[]> {
  return invoke("get_audit_events");
}

/** Recomputes the desktop audit hash chain and reports the first break, if any. */
export async function verifyAuditChain(): Promise<AuditChainReport> {
  return invoke("verify_audit_chain");
}

export async function exportBackup(): Promise<BackupPayload> {
  return invoke("export_backup");
}

export async function importBackup(
  payload: BackupPayload,
  replaceExisting = true,
): Promise<void> {
  return invoke("import_backup", { payload, replaceExisting });
}

export async function openExternalUrl(url: string): Promise<void> {
  const normalized = url.trim();
  if (!normalized) {
    return;
  }

  const native = desktopInvoke();
  if (native) {
    await native("open_external_url", { url: normalized });
    return;
  }

  window.open(normalized, "_blank", "noopener,noreferrer");
}

