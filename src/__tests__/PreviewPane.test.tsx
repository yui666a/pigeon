import { render, screen } from "@testing-library/react";
import { describe, it, expect } from "vitest";
import { PreviewPane } from "../components/embedding-map/PreviewPane";
import { formatFullDate } from "../utils/date";

describe("PreviewPane", () => {
  it("shows the date in local time instead of the stored UTC string", () => {
    const date = "2026-04-13T01:00:00Z";
    render(
      <PreviewPane
        loading={false}
        preview={{ mail_id: "m1", subject: "件名", from_addr: "a@example.com", date, body_excerpt: "" }}
      />,
    );
    expect(screen.queryByText(date)).not.toBeInTheDocument();
    expect(screen.getByText(formatFullDate(date))).toBeInTheDocument();
  });
});
