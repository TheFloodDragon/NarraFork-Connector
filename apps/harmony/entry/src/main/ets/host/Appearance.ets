import { common, ConfigurationConstant } from '@kit.AbilityKit';
import { i18n } from '@kit.LocalizationKit';
import { Connector, Policy } from './Connector';

export function text(locale: string, zh: string, en: string): string {
  const selected = locale !== 'system' ? locale : i18n.System.getSystemLanguage();
  return selected.toLowerCase().startsWith('zh') ? zh : en;
}
export function applyAppearance(policy: Policy, ctx: common.UIAbilityContext, core: Connector): void {
  if (!core.acceptGlobalAppearance(policy)) return;
  const language = policy.settings['language']?.value;
  AppStorage.setOrCreate<string>('nfLocale', typeof language === 'string' ? language : 'system');
  const theme = policy.settings['theme']?.value;
  const mode = theme === 'dark' ? ConfigurationConstant.ColorMode.COLOR_MODE_DARK :
    (theme === 'light' ? ConfigurationConstant.ColorMode.COLOR_MODE_LIGHT : ConfigurationConstant.ColorMode.COLOR_MODE_NOT_SET);
  try { ctx.getApplicationContext().setColorMode(mode); } catch {}
}
