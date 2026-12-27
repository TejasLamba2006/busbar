import { NextResponse } from "next/server";
import { reportFreepiImpression } from "open-sse/services/freepiAds.js";
import { getFreepiToken } from "../../connection";

// POST /api/free-pi/ad/impression {connectionId, adId} - a person saw the ad we served.
export async function POST(request) {
  const { connectionId, adId } = await request.json().catch(() => ({}));
  if (!connectionId || !adId) {
    return NextResponse.json({ error: "connectionId and adId are required" }, { status: 400 });
  }
  try {
    const token = await getFreepiToken(connectionId);
    if (!token) return NextResponse.json({ error: "FreePi connection not found" }, { status: 404 });
    const recorded = await reportFreepiImpression(connectionId, token, adId);
    if (recorded === null) return NextResponse.json({ error: "No unreported ad with this id was served" }, { status: 409 });
    if (!recorded) return NextResponse.json({ error: "FreePi refused the impression" }, { status: 502 });
    return NextResponse.json({ recorded: true });
  } catch (error) {
    console.log("Error reporting FreePi ad impression:", error.message);
    return NextResponse.json({ error: "Failed to report impression" }, { status: 502 });
  }
}
