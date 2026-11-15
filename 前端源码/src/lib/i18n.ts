import i18n from "i18next";
import { initReactI18next } from "react-i18next";
import { invoke } from "@tauri-apps/api/core";

const STORAGE_KEY = "i18nextLng";

type TranslationBundle = Record<string, unknown>;
type LocaleLoader = () => Promise<{ default: TranslationBundle }>;

const localeLoaders: Record<string, LocaleLoader> = {
  zh: () => import("@/locales/zh.json"),
  en: () => import("@/locales/en.json"),
  "zh-TW": () => import("@/locales/zh-TW.json"),
  fr: () => import("@/locales/fr.json"),
  ja: () => import("@/locales/ja.json"),
  de: () => import("@/locales/de.json"),
};
const loadedLocales = new Map<string, TranslationBundle>();

function readStoredLang(): string | null {
  try {
    return localStorage.getItem(STORAGE_KEY);
  } catch {
    return null;
  }
}

function writeStoredLang(lang: string): void {
  try {
    localStorage.setItem(STORAGE_KEY, lang);
  } catch {}
}

async function getSystemLocale(): Promise<string> {
  try {
    const locale = await invoke<string>("get_system_locale");
    const localeMap: Record<string, string> = {
      "zh-Hans": "zh",
      "zh-Hant": "zh-TW",
      fr: "fr",
      ja: "ja",
      de: "de",
    };
    return localeMap[locale] || "zh";
  } catch {
    return "zh";
  }
}

async function loadLocale(lang: string): Promise<TranslationBundle> {
  const normalized = localeLoaders[lang] ? lang : "zh";
  const cached = loadedLocales.get(normalized);
  if (cached) return cached;
  const bundle = (await localeLoaders[normalized]()).default;
  loadedLocales.set(normalized, bundle);
  if (i18n.isInitialized && typeof i18n.addResourceBundle === "function") {
    i18n.addResourceBundle(normalized, "translation", bundle, true, true);
  }
  return bundle;
}

async function initI18n() {
  let initialLang = readStoredLang();
  if (!initialLang) {
    initialLang = await getSystemLocale();
    writeStoredLang(initialLang);
  }
  if (!localeLoaders[initialLang]) initialLang = "zh";

  const initialBundle = await loadLocale(initialLang);
  await i18n.use(initReactI18next).init({
    resources: {
      [initialLang]: { translation: initialBundle },
    },
    lng: initialLang,
    fallbackLng: "zh",
    supportedLngs: ["zh", "en", "zh-TW", "fr", "ja", "de"],
    interpolation: {
      escapeValue: false,
    },
  });

  if (typeof i18n.changeLanguage === "function") {
    const originalChangeLanguage = i18n.changeLanguage.bind(i18n);
    i18n.changeLanguage = (async (lng: string) => {
      await loadLocale(lng);
      return originalChangeLanguage(lng);
    }) as typeof i18n.changeLanguage;
  }

  i18n.on("languageChanged", (lng) => {
    writeStoredLang(lng);
  });

  return i18n;
}

initI18n().catch((err) => {
  console.error("[i18n] 初始化失败：", err);
});

export default i18n;
