import { codegenNativeComponent, type ViewProps, type ColorValue, type CodegenTypes } from 'react-native';
export interface NativeProps extends ViewProps {
  interactive?: boolean;
  effect?: CodegenTypes.WithDefault<'clear' | 'regular' | 'none', 'regular'>;
  animated?: CodegenTypes.WithDefault<boolean, true>;
  animationDuration?: CodegenTypes.WithDefault<CodegenTypes.Float, 0>;
  hasAnimationDuration?: CodegenTypes.WithDefault<boolean, false>;
  tintColor?: ColorValue;
  colorScheme?: CodegenTypes.WithDefault<'light' | 'dark' | 'system', 'system'>;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'LiquidGlassView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "LiquidGlassView",
  validAttributes: {
    interactive: true,
    effect: true,
    animated: true,
    animationDuration: true,
    hasAnimationDuration: true,
    tintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    colorScheme: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
