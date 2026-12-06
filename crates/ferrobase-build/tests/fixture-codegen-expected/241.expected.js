import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type RCTSafeAreaViewNativeProps = Readonly<{
  ...ViewProps
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'SafeAreaView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "SafeAreaView",
  validAttributes: {}
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
