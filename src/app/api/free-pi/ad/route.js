import { NextResponse } from "next/server";
import { fetchFreepiAd } from "open-sse/services/freepiAds.js";
import { getFreepiToken } from "../connection";

export const dynamic = "force-dynamic";

// GET /api/free-pi/ad?connectionId= - the ad to show on the FreePi provider page.
export async function GET(request) {
  const connectionId = new URL(request.url).searchParams.get("connectionId");
  try {
    const token = await getFreepiToken(connectionId);
    if (!token) return NextResponse.json({ error: "FreePi connection not found" }, { status: 404 });
    return NextResponse.json({ ad: await fetchFreepiAd(connectionId, token) });
  } catch (error) {
    console.log("Error fetching FreePi ad:", error.message);
    return NextResponse.json({ ad: null });
  }
}
