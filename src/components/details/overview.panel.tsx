import type { DetailsPanel } from "../slots";

const overview: DetailsPanel = {
  order: 0,
  Component: ({ machine }) => (
    <dl className="facts">
      <dt>Size</dt>
      <dd>{machine.plan}</dd>
      <dt>Region</dt>
      <dd>{machine.region}</dd>
      <dt>Image</dt>
      <dd>{machine.image}</dd>
      {machine.localPort !== null && (
        <>
          <dt>T3 Code</dt>
          <dd>127.0.0.1:{machine.localPort}</dd>
        </>
      )}
    </dl>
  ),
};

export default overview;
