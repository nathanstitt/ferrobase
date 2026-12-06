import type { ViewProps } from '../../../../../Libraries/Components/View/ViewPropTypes';
import type { HostComponent } from '../../../types/HostComponent';
import codegenNativeComponent from '../../../../../Libraries/Utilities/codegenNativeComponent';
type AndroidHorizontalScrollContentViewNativeProps = Readonly<{
  ...ViewProps,
  removeClippedSubviews?: ?boolean,
}>;
type NativeType = HostComponent<AndroidHorizontalScrollContentViewNativeProps>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
let nativeComponentName = 'AndroidHorizontalScrollContentView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "AndroidHorizontalScrollContentView",
  validAttributes: {
    removeClippedSubviews: true
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
