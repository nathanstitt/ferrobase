import type { ColorValue, ViewProps } from 'react-native';
import type { Float } from 'react-native/Libraries/Types/CodegenTypes';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
interface NativeProps extends ViewProps {
  systemName: string;
  size?: Float;
  fitToBounds?: boolean;
  tintColor?: ColorValue;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'OneMacImage';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneMacImage",
  validAttributes: {
    systemName: true,
    size: true,
    fitToBounds: true,
    tintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
