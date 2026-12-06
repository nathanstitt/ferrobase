/* eslint-disable import-x/no-default-export */

import { codegenNativeComponent, type CodegenTypes, type ColorValue, type ViewProps } from 'react-native';
export interface NativeProps extends ViewProps {
  name: string;
  variant?: string | undefined;
  weight?: CodegenTypes.WithDefault<0 | 100 | 200 | 300 | 400 | 500 | 600 | 700, 0>;
  fill?: CodegenTypes.WithDefault<CodegenTypes.Int32, -1>;
  size: CodegenTypes.Float;
  color?: ColorValue | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'ReactNavigationMaterialSymbolView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "ReactNavigationMaterialSymbolView",
  validAttributes: {
    name: true,
    variant: true,
    weight: true,
    fill: true,
    size: true,
    color: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
