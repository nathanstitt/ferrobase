import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { ColorValue } from '../../../../../Libraries/StyleSheet/StyleSheet';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type InputAccessoryNativeProps = Readonly<{
  ...ViewProps,
  backgroundColor?: ?ColorValue,
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'RCTInputAccessoryView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RCTInputAccessoryView",
  validAttributes: {
    backgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
