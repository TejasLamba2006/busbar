export default {
  id: "sarvam",
  alias: "sarvam",
  uiAlias: "sarvam",
  display: {
    name: "Sarvam AI",
    icon: "public",
    color: "#0EA5E9",
    textIcon: "SV",
    website: "https://docs.sarvam.ai",
    notice: {
      text: "₹1,000 in free signup credits, never expire",
      apiKeyUrl: "https://docs.sarvam.ai"
    }
  },
  category: "freeTier",
  authType: "apikey",
  authModes: [
    "apikey"
  ],
  transport: {
    baseUrl: "https://api.sarvam.ai/v1/chat/completions"
  },
  models: [
    { id: "sarvam-105b", name: "Sarvam 105B", contextLength: 131072 },
    { id: "sarvam-30b", name: "Sarvam 30B", contextLength: 65536 },
    { id: "saarika:v2.5", name: "Saarika v2.5", params: ["language"], kind: "stt" }
  ],
  serviceKinds: ["llm", "stt"],
  sttConfig: {
    baseUrl: "https://api.sarvam.ai/speech-to-text",
    authType: "apikey",
    authHeader: "api-subscription-key",
    format: "sarvam-stt"
  }
};
