"use client";

import { useEffect, useRef, useState } from "react";
import { Badge, Card } from "@/shared/components";
import { watchAdView } from "@/shared/utils/watchAdView";

export default function FreePiAdBanner({ connectionId }) {
  const [loaded, setLoaded] = useState(null);
  const cardRef = useRef(null);
  const reportedRef = useRef(null);
  // An ad fetched for another connection is never shown or reported for this one.
  const ad = loaded?.connectionId === connectionId ? loaded.ad : null;

  useEffect(() => {
    let cancelled = false;
    fetch(`/api/free-pi/ad?connectionId=${encodeURIComponent(connectionId)}`, { cache: "no-store" })
      .then((res) => (res.ok ? res.json() : null))
      .then((data) => {
        if (!cancelled && data?.ad) setLoaded({ connectionId, ad: data.ad });
      })
      .catch(() => {});
    return () => { cancelled = true; };
  }, [connectionId]);

  useEffect(() => {
    if (!ad || reportedRef.current === ad) return undefined;
    return watchAdView(cardRef.current, () => {
      reportedRef.current = ad;
      fetch("/api/free-pi/ad/impression", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ connectionId, adId: ad.adId }),
      }).catch(() => {});
    });
  }, [ad, connectionId]);

  if (!ad) return null;

  return (
    <Card ref={cardRef} padding="sm" role="complementary" aria-label="Sponsored">
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center">
        <div className="flex min-w-0 flex-1 items-start gap-3">
          {ad.imageUrl && (
            // eslint-disable-next-line @next/next/no-img-element -- advertiser host is not known at build time
            <img src={ad.imageUrl} alt="" className="size-12 shrink-0 rounded-lg object-cover" />
          )}
          <div className="min-w-0">
            <div className="mb-1 flex flex-wrap items-center gap-2">
              <Badge size="sm" icon="campaign">Sponsored</Badge>
              {ad.brandName && <span className="text-xs text-text-muted">{ad.brandName}</span>}
            </div>
            <p className="break-words text-sm font-semibold text-text-main">{ad.headline}</p>
            <p className="break-words text-xs text-text-muted">{ad.body}</p>
          </div>
        </div>
        {ad.clickUrl && ad.cta && (
          <a
            href={ad.clickUrl}
            target="_blank"
            rel="noopener noreferrer sponsored"
            className="inline-flex shrink-0 justify-center rounded-lg border border-border-subtle px-3 py-1.5 text-xs font-medium text-text-main hover:bg-surface-2"
          >
            {ad.cta}
          </a>
        )}
      </div>
    </Card>
  );
}
