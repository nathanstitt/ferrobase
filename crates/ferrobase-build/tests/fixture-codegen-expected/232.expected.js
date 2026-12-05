import type { HostComponent } from '../../src/private/types/HostComponent';
import requireNativeComponent from '../../Libraries/ReactNative/requireNativeComponent';
import UIManager from '../ReactNative/UIManager';
type NativeComponentOptions = Readonly<{
  interfaceOnly?: boolean,
  paperComponentName?: string,
  paperComponentNameDeprecated?: string,
  excludedPlatforms?: ReadonlyArray<'iOS' | 'android'>,
}>;
export type NativeComponentType<T: {...}> = HostComponent<T>;
function codegenNativeComponent<Props: {...}>(componentName: string, options?: NativeComponentOptions): HostComponent<Props> {
  if (global.RN$Bridgeless === true && __DEV__) {
    console.warn(`Codegen didn't run for ${componentName}. This will be an error in the future. Make sure you are using @react-native/babel-preset when building your JavaScript code.`);
  }
  let componentNameInUse = options && options.paperComponentName != null ? options.paperComponentName : componentName;
  if (options != null && options.paperComponentNameDeprecated != null) {
    if (UIManager.hasViewManagerConfig(componentName)) {
      componentNameInUse = componentName;
    } else if (options.paperComponentNameDeprecated != null && UIManager.hasViewManagerConfig(options.paperComponentNameDeprecated)) {
      componentNameInUse = options.paperComponentNameDeprecated;
    } else {
      throw new Error(`Failed to find native component for either ${componentName} or ${options.paperComponentNameDeprecated ?? '(unknown)'}`);
    }
  }
  return (requireNativeComponent<Props>(componentNameInUse): HostComponent<Props>);
}
export default codegenNativeComponent;
