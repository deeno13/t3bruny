import { PowerButton, PowerProblem } from "../machine-actions";
import type { DetailsPanel } from "../slots";

const power: DetailsPanel = { order: 20, zone: "actions", Component: PowerButton, Attention: PowerProblem };

export default power;
