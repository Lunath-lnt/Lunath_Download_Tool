"use client";

import {
  Box,
  Button,
  Flex,
  HStack,
  Input,
  Text,
  VStack,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import {
  Check,
  Copy,
  Globe2,
  Pencil,
  Plus,
  Server,
  Trash2,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Panel } from "@/components/ui/panel";
import { CustomSelect } from "@/components/special/custom-select";
import { explainErrorText } from "@/lib/error-explain";

type ProxyProtocol = "http" | "https" | "socks4" | "socks4a" | "socks5";
type ProxyAction = "direct" | "system" | "proxy";

interface ProxyProfileView {
  id: string;
  name: string;
  protocol: ProxyProtocol;
  host: string;
  port: number;
  username: string;
  hasPassword: boolean;
}

interface ProxyRule {
  id: string;
  pattern: string;
  action: ProxyAction;
  proxyId?: string | null;
}

interface ProxyPolicy {
  defaultAction: ProxyAction;
  defaultProxyId?: string | null;
  rules: ProxyRule[];
}

const EMPTY_POLICY: ProxyPolicy = {
  defaultAction: "direct",
  defaultProxyId: null,
  rules: [],
};

const L = {
  zh: {
    proxyTitle: "代理管理",
    proxyDesc: "全局代理、按地址规则代理与强制直连。密码由 Windows DPAPI 加密保存。",
    addProfile: "新增代理",
    editProfile: "编辑代理",
    saveProfile: "保存代理",
    cancelEdit: "取消编辑",
    name: "名称",
    protocol: "协议",
    host: "主机",
    port: "端口",
    username: "用户名（可选）",
    password: "密码（编辑时留空表示不修改）",
    newPassword: "密码（可选）",
    noProfiles: "尚未添加代理配置",
    defaultRoute: "默认线路",
    direct: "直连",
    system: "跟随系统",
    useProxy: "使用代理",
    rulePattern: "地址规则（host、*.example.com 或 URL 通配）",
    addRule: "添加规则",
    savePolicy: "保存代理策略",
    ruleEmpty: "尚未添加地址规则",
    mcpTitle: "AI Agent · MCP",
    mcpDesc: "复制完整的 Streamable HTTP 客户端配置。",
    copyMcp: "复制 MCP 配置",
    copied: "已复制",
    saved: "已保存",
    failed: "操作失败",
    deleteConfirm: "删除该代理配置？",
  },
  en: {
    proxyTitle: "Proxy management",
    proxyDesc: "Global proxy, per-address proxy rules and forced direct connections. Passwords are encrypted with Windows DPAPI.",
    addProfile: "Add proxy",
    editProfile: "Edit proxy",
    saveProfile: "Save proxy",
    cancelEdit: "Cancel",
    name: "Name",
    protocol: "Protocol",
    host: "Host",
    port: "Port",
    username: "Username (optional)",
    password: "Password (leave blank to keep current)",
    newPassword: "Password (optional)",
    noProfiles: "No proxy profiles yet",
    defaultRoute: "Default route",
    direct: "Direct",
    system: "System proxy",
    useProxy: "Use proxy",
    rulePattern: "Address rule (host, *.example.com or URL wildcard)",
    addRule: "Add rule",
    savePolicy: "Save proxy policy",
    ruleEmpty: "No address rules yet",
    mcpTitle: "AI Agent · MCP",
    mcpDesc: "Copy a complete Streamable HTTP client configuration.",
    copyMcp: "Copy MCP config",
    copied: "Copied",
    saved: "Saved",
    failed: "Operation failed",
    deleteConfirm: "Delete this proxy profile?",
  },
} as const;

let localRuleSeq = 0;
function newRuleId() {
  localRuleSeq += 1;
  return `local-rule-${Date.now()}-${localRuleSeq}`;
}

function SettingsSections({ section }: { section: "proxy" | "mcp" }) {
  const { i18n } = useTranslation();
  const lang = i18n.language?.startsWith("zh") ? "zh" : "en";
  const text = L[lang];
  const toast = useToast();
  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subText = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");
  const fieldBg = useColorModeValue("white", "#15161a");
  const fieldBorder = useColorModeValue("rgba(15,23,42,0.18)", "rgba(255,255,255,0.22)");

  const [profiles, setProfiles] = useState<ProxyProfileView[]>([]);
  const [policy, setPolicy] = useState<ProxyPolicy>(EMPTY_POLICY);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [name, setName] = useState("");
  const [protocol, setProtocol] = useState<ProxyProtocol>("http");
  const [host, setHost] = useState("");
  const [port, setPort] = useState("8080");
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [rulePattern, setRulePattern] = useState("");
  const [ruleAction, setRuleAction] = useState<ProxyAction>("direct");
  const [ruleProxyId, setRuleProxyId] = useState("");
  const [busy, setBusy] = useState(false);
  const [mcpCopied, setMcpCopied] = useState(false);

  const notify = useCallback(
    (title: string, status: "success" | "error" | "warning" = "success") => {
      toast({
        id: "ldt-settings",
        containerStyle: { maxW: "380px" },
        title,
        status,
        duration: 2800,
        isClosable: true,
      });
    },
    [toast],
  );

  const load = useCallback(async () => {
    try {
      const [list, savedPolicy] = await Promise.all([
        invoke<ProxyProfileView[]>("proxy_list"),
        invoke<ProxyPolicy>("proxy_policy_get"),
      ]);
      setProfiles(list);
      setPolicy({ ...EMPTY_POLICY, ...savedPolicy, rules: savedPolicy.rules || [] });
      if (list.length > 0) setRuleProxyId((current) => current || list[0].id);
    } catch (e) {
      notify(explainErrorText(e), "error");
    }
  }, [notify]);

  useEffect(() => {
    if (section === "proxy") void load();
  }, [load, section]);

  const proxyOptions = useMemo(
    () => profiles.map((p) => ({ value: p.id, label: `${p.name} (${p.protocol})` })),
    [profiles],
  );

  const resetForm = () => {
    setEditingId(null);
    setName("");
    setProtocol("http");
    setHost("");
    setPort("8080");
    setUsername("");
    setPassword("");
  };

  const saveProfile = async () => {
    if (!name.trim() || !host.trim() || busy) return;
    const parsedPort = Number(port);
    if (!Number.isInteger(parsedPort) || parsedPort < 1 || parsedPort > 65535) {
      notify("1-65535", "error");
      return;
    }
    setBusy(true);
    try {
      await invoke("proxy_save", {
        profile: {
          id: editingId,
          name: name.trim(),
          protocol,
          host: host.trim(),
          port: parsedPort,
          username: username.trim(),
          password: password || null,
          clearPassword: false,
        },
      });
      resetForm();
      await load();
      notify(text.saved);
    } catch (e) {
      notify(`${text.failed}: ${explainErrorText(e)}`, "error");
    } finally {
      setBusy(false);
    }
  };

  const editProfile = (p: ProxyProfileView) => {
    setEditingId(p.id);
    setName(p.name);
    setProtocol(p.protocol);
    setHost(p.host);
    setPort(String(p.port));
    setUsername(p.username);
    setPassword("");
  };

  const deleteProfile = async (id: string) => {
    if (!window.confirm(text.deleteConfirm)) return;
    try {
      await invoke("proxy_delete", { id });
      await load();
      notify(text.saved);
    } catch (e) {
      notify(`${text.failed}: ${explainErrorText(e)}`, "error");
    }
  };

  const savePolicy = async () => {
    setBusy(true);
    try {
      const cleanPolicy: ProxyPolicy = {
        defaultAction: policy.defaultAction,
        defaultProxyId:
          policy.defaultAction === "proxy" ? policy.defaultProxyId || profiles[0]?.id || null : null,
        rules: policy.rules.map((r) => ({
          ...r,
          proxyId: r.action === "proxy" ? r.proxyId || profiles[0]?.id || null : null,
        })),
      };
      await invoke("proxy_policy_set", { policy: cleanPolicy });
      setPolicy(cleanPolicy);
      notify(text.saved);
    } catch (e) {
      notify(`${text.failed}: ${explainErrorText(e)}`, "error");
    } finally {
      setBusy(false);
    }
  };

  const addRule = () => {
    const pattern = rulePattern.trim();
    if (!pattern) return;
    if (ruleAction === "proxy" && !ruleProxyId && profiles.length > 0) return;
    const rule: ProxyRule = {
      id: newRuleId(),
      pattern,
      action: ruleAction,
      proxyId: ruleAction === "proxy" ? ruleProxyId || profiles[0]?.id || null : null,
    };
    setPolicy((p) => ({ ...p, rules: [...p.rules, rule] }));
    setRulePattern("");
  };

  const copyMcp = async () => {
    try {
      const cfg = await invoke<string>("mcp_client_config");
      const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
      await writeText(cfg);
      setMcpCopied(true);
      window.setTimeout(() => setMcpCopied(false), 1600);
      notify(text.copied);
    } catch (e) {
      notify(`${text.failed}: ${explainErrorText(e)}`, "error");
    }
  };

  const sectionTitle = (icon: ReactNode, title: string, desc: string) => (
    <HStack align="flex-start" spacing={2}>
      <Box color="blue.400" mt="1px" flexShrink={0}>
        {icon}
      </Box>
      <Box minW={0}>
        <Text fontSize="13.5px" fontWeight="600" color={textColor}>
          {title}
        </Text>
        <Text fontSize="12px" color={subText} lineHeight="1.55">
          {desc}
        </Text>
      </Box>
    </HStack>
  );

  const inputProps = {
    className: "ldt-input",
    h: "36px",
    fontSize: "12.5px",
    color: textColor,
    bg: fieldBg,
    borderColor: fieldBorder,
    borderRadius: "8px",
    _placeholder: { color: subText },
  } as const;

  return (
    <VStack
      className={section === "proxy" ? "ldt-proxy-settings" : "ldt-fullmode-settings"}
      align="stretch"
      spacing={5}
    >
      {section === "proxy" && (
      <Panel id="settings-proxy" className="ldt-settings-module" px={5} py={4}>
        <VStack align="stretch" spacing={4}>
          <Text className="ldt-module-kicker">NETWORK ROUTING / PROXY</Text>
          {sectionTitle(<Globe2 size={16} />, text.proxyTitle, text.proxyDesc)}

          <Box borderTop="1px solid" borderColor={divider} pt={4}>
            <Text fontSize="12px" fontWeight="600" color={textColor} mb={2}>
              {editingId ? text.editProfile : text.addProfile}
            </Text>
            <Flex gap={2} wrap="wrap" align="center">
              <Input
                {...inputProps}
                w="150px"
                placeholder={text.name}
                value={name}
                onChange={(e) => setName(e.target.value)}
              />
              <CustomSelect
                value={protocol}
                onChange={(v) => setProtocol(v as ProxyProtocol)}
                options={[
                  { value: "http", label: "HTTP" },
                  { value: "https", label: "HTTPS" },
                  { value: "socks4", label: "SOCKS4" },
                  { value: "socks4a", label: "SOCKS4a" },
                  { value: "socks5", label: "SOCKS5" },
                ]}
                width="112px"
                height="36px"
              />
              <Input
                {...inputProps}
                w="180px"
                placeholder={text.host}
                value={host}
                onChange={(e) => setHost(e.target.value)}
              />
              <Input
                {...inputProps}
                w="86px"
                placeholder={text.port}
                inputMode="numeric"
                value={port}
                onChange={(e) => setPort(e.target.value.replace(/[^0-9]/g, ""))}
              />
              <Input
                {...inputProps}
                w="140px"
                placeholder={text.username}
                value={username}
                onChange={(e) => setUsername(e.target.value)}
              />
              <Input
                {...inputProps}
                w="180px"
                type="password"
                autoComplete="new-password"
                placeholder={editingId ? text.password : text.newPassword}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
              <Button
                size="sm"
                h="36px"
                colorScheme="blue"
                leftIcon={<Plus size={14} />}
                isLoading={busy}
                isDisabled={!name.trim() || !host.trim()}
                onClick={() => void saveProfile()}
              >
                {text.saveProfile}
              </Button>
              {editingId && (
                <Button size="sm" h="36px" variant="ghost" onClick={resetForm}>
                  {text.cancelEdit}
                </Button>
              )}
            </Flex>

            <VStack align="stretch" spacing={1} mt={3}>
              {profiles.length === 0 ? (
                <Text fontSize="12px" color={subText}>
                  {text.noProfiles}
                </Text>
              ) : (
                profiles.map((p) => (
                  <HStack
                    key={p.id}
                    spacing={3}
                    py={2}
                    borderTop="1px solid"
                    borderColor={divider}
                    justify="space-between"
                  >
                    <Box minW={0}>
                      <Text fontSize="12.5px" color={textColor} fontWeight="600" isTruncated>
                        {p.name} · {p.protocol.toUpperCase()} · {p.host}:{p.port}
                      </Text>
                      <Text fontSize="11.5px" color={subText}>
                        {p.username ? `${p.username} · ` : ""}
                        {p.hasPassword ? "••••••••" : "—"}
                      </Text>
                    </Box>
                    <HStack spacing={1} flexShrink={0}>
                      <Button
                        size="xs"
                        variant="ghost"
                        leftIcon={<Pencil size={12} />}
                        onClick={() => editProfile(p)}
                      >
                        {text.editProfile}
                      </Button>
                      <Button
                        size="xs"
                        variant="ghost"
                        colorScheme="red"
                        leftIcon={<Trash2 size={12} />}
                        onClick={() => void deleteProfile(p.id)}
                      >
                        {lang === "zh" ? "删除" : "Delete"}
                      </Button>
                    </HStack>
                  </HStack>
                ))
              )}
            </VStack>
          </Box>

          <Box borderTop="1px solid" borderColor={divider} pt={4}>
            <Text fontSize="12px" fontWeight="600" color={textColor} mb={2}>
              {text.defaultRoute}
            </Text>
            <HStack spacing={2} wrap="wrap">
              <CustomSelect
                value={policy.defaultAction}
                onChange={(v) =>
                  setPolicy((p) => ({ ...p, defaultAction: v as ProxyAction }))
                }
                options={[
                  { value: "direct", label: text.direct },
                  { value: "system", label: text.system },
                  { value: "proxy", label: text.useProxy },
                ]}
                width="150px"
                height="36px"
              />
              {policy.defaultAction === "proxy" && (
                <CustomSelect
                  value={policy.defaultProxyId || profiles[0]?.id || ""}
                  onChange={(v) => setPolicy((p) => ({ ...p, defaultProxyId: v }))}
                  options={proxyOptions}
                  width="220px"
                  height="36px"
                />
              )}
            </HStack>

            <VStack align="stretch" spacing={2} mt={4}>
              {policy.rules.length === 0 ? (
                <Text fontSize="12px" color={subText}>
                  {text.ruleEmpty}
                </Text>
              ) : (
                policy.rules.map((rule, index) => (
                  <Flex
                    key={rule.id}
                    gap={2}
                    align="center"
                    wrap="wrap"
                    py={2}
                    borderTop={index === 0 ? "none" : "1px solid"}
                    borderColor={divider}
                  >
                    <Text fontSize="12px" color={textColor} flex="1" minW="180px" isTruncated>
                      {rule.pattern}
                    </Text>
                    <CustomSelect
                      value={rule.action}
                      onChange={(v) =>
                        setPolicy((p) => ({
                          ...p,
                          rules: p.rules.map((r) =>
                            r.id === rule.id
                              ? {
                                  ...r,
                                  action: v as ProxyAction,
                                  proxyId: v === "proxy" ? r.proxyId || profiles[0]?.id : null,
                                }
                              : r,
                          ),
                        }))
                      }
                      options={[
                        { value: "direct", label: text.direct },
                        { value: "system", label: text.system },
                        { value: "proxy", label: text.useProxy },
                      ]}
                      width="135px"
                      height="34px"
                    />
                    {rule.action === "proxy" && (
                      <CustomSelect
                        value={rule.proxyId || profiles[0]?.id || ""}
                        onChange={(v) =>
                          setPolicy((p) => ({
                            ...p,
                            rules: p.rules.map((r) =>
                              r.id === rule.id ? { ...r, proxyId: v } : r,
                            ),
                          }))
                        }
                        options={proxyOptions}
                        width="190px"
                        height="34px"
                      />
                    )}
                    <Button
                      size="xs"
                      variant="ghost"
                      colorScheme="red"
                      aria-label="delete rule"
                      onClick={() =>
                        setPolicy((p) => ({
                          ...p,
                          rules: p.rules.filter((r) => r.id !== rule.id),
                        }))
                      }
                    >
                      <Trash2 size={13} />
                    </Button>
                  </Flex>
                ))
              )}
            </VStack>

            <Flex gap={2} mt={3} wrap="wrap">
              <Input
                {...inputProps}
                flex="1"
                minW="220px"
                placeholder={text.rulePattern}
                value={rulePattern}
                onChange={(e) => setRulePattern(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && addRule()}
              />
              <CustomSelect
                value={ruleAction}
                onChange={(v) => setRuleAction(v as ProxyAction)}
                options={[
                  { value: "direct", label: text.direct },
                  { value: "system", label: text.system },
                  { value: "proxy", label: text.useProxy },
                ]}
                width="135px"
                height="36px"
              />
              {ruleAction === "proxy" && (
                <CustomSelect
                  value={ruleProxyId || profiles[0]?.id || ""}
                  onChange={setRuleProxyId}
                  options={proxyOptions}
                  width="190px"
                  height="36px"
                />
              )}
              <Button
                size="sm"
                h="36px"
                variant="outline"
                leftIcon={<Plus size={14} />}
                isDisabled={!rulePattern.trim()}
                onClick={addRule}
              >
                {text.addRule}
              </Button>
            </Flex>
            <Button
              mt={3}
              size="sm"
              colorScheme="blue"
              leftIcon={<Check size={14} />}
              isLoading={busy}
              onClick={() => void savePolicy()}
            >
              {text.savePolicy}
            </Button>
          </Box>
        </VStack>
      </Panel>
      )}

      {section === "mcp" && (
      <Panel id="fullmode-mcp" className="ldt-fullmode-module" px={5} py={4}>
        <VStack align="stretch" spacing={4}>
          <Text className="ldt-module-kicker">AI AGENT LINK / 03</Text>
          {sectionTitle(<Server size={16} />, text.mcpTitle, text.mcpDesc)}
          <Flex gap={2} wrap="wrap">
            <Button
              size="sm"
              colorScheme="blue"
              leftIcon={mcpCopied ? <Check size={14} /> : <Copy size={14} />}
              onClick={() => void copyMcp()}
            >
              {text.copyMcp}
            </Button>
          </Flex>
        </VStack>
      </Panel>
      )}
    </VStack>
  );
}

export function ProxySettings() {
  return <SettingsSections section="proxy" />;
}

export function FullModeSettings() {
  return <SettingsSections section="mcp" />;
}
