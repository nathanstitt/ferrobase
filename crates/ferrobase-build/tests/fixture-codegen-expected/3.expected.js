import { codegenNativeComponent, type ViewProps, type CodegenTypes } from 'react-native';
export interface NativeProps extends ViewProps {
  /**
   * The distance between elements at which they begin to merge.
   * Defaults to 0.
   */
  spacing?: CodegenTypes.Float;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'LiquidGlassContainerView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "LiquidGlassContainerView",
  validAttributes: {
    spacing: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
